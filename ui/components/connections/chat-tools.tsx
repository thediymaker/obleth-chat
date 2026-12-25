"use client";

// The chat side of connections, for the chat page to render: which clusters and MCP
// servers the model may use in one chat, and Auto mode (tools run without asking).
// Every active connection is on unless switched off for that chat. A new chat keeps
// its choices in lib/chat/tools-draft.ts until it is created; then the store's
// `applyToolsDraft(id)` saves them.
//
//   <ToolsButton chatId={id} disabled={streaming} />   the composer's Tools 2/3 button
//   <ToolsContextSection chatId={id} />                the context panel's Tools block
//   useChatTools(id).auto                              whether Auto mode is on

import { useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { Link2, Zap } from "lucide-react";
import Link from "next/link";
import { useEffect, useState, useSyncExternalStore } from "react";
import { toast } from "sonner";
import { Eyebrow } from "@/components/app-shell/page";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { DetailRow, FormActions, FormDialog, Pill } from "@/components/manage/kit";
import { api } from "@/lib/api";
import { chatToolsKey, chatToolsPath, dropHeldTool, heldTools, setToolsDraft, subscribeToolsDraft, toolsDraft, toolsHeldVersion } from "@/lib/chat/tools-draft";
import { useCapabilities } from "@/lib/queries";
import { cn } from "@/lib/utils";
import { KINDS, kindOf, type Connection } from "./connections";
import { count } from "@/lib/format";

export interface ChatTool {
  id: string;
  kind: string;
  name: string;
  shared?: boolean;
  /** How many tools it offers. */
  tools: number;
  on: boolean;
  /** Whether its changing calls wait for the person's Allow. */
  confirmActions?: boolean;
}

/** A folder set to Read offers list, read and search. */
const FOLDER_READ_TOOLS = 3;

const useDraft = () => useSyncExternalStore(subscribeToolsDraft, toolsDraft, toolsDraft);
const useHeld = (chatId: string | null) => {
  useSyncExternalStore(subscribeToolsDraft, toolsHeldVersion, toolsHeldVersion);
  return heldTools(chatId);
};

/** The tools of one chat (or of the new chat, with no id), and whether Auto mode is on. */
export function useChatTools(chatId: string | null) {
  const capabilities = useCapabilities().data;
  const enabled = !!capabilities?.features?.connections;
  const autoAllowed = !!capabilities?.features?.autoMode;
  const d = useDraft();
  // Choices the chat was created with that are not saved yet still count: they are saved first.
  const held = useHeld(chatId);
  const query = useQuery({
    queryKey: chatToolsKey(chatId),
    enabled,
    queryFn: async (): Promise<{ list: ChatTool[]; auto: boolean; afterFolder?: boolean }> => {
      try {
        if (chatId) {
          const r = await api.request<{ connections?: ChatTool[]; auto?: boolean; afterFolder?: boolean }>(chatToolsPath(chatId));
          return { list: r.connections ?? [], auto: !!r.auto, afterFolder: !!r.afterFolder };
        }
        const r = await api.request<{ connections?: Connection[] }>("/api/connections");
        return { list: (r.connections ?? []).filter((c) => c.active).map((c) => ({ id: c.id, kind: c.kind, name: c.name, shared: c.shared, tools: c.tools.length, on: true, confirmActions: c.confirmActions })), auto: false };
      } catch (e) {
        if ((e as Error).name === "AbortError") throw e;
        return { list: [], auto: false };
      }
    },
  });
  const raw: { list: ChatTool[]; auto: boolean; afterFolder?: boolean } = query.data ?? { list: [], auto: false };
  const list = chatId ? raw.list.map((c) => (held?.off.has(c.id) ? { ...c, on: false } : c)) : raw.list.map((c) => ({ ...c, on: !d.off.has(c.id) }));
  const auto = chatId ? raw.auto || !!held?.auto : d.auto;
  // Once the chat has read from a folder, Auto mode stops covering changes through its other tools.
  return { list, auto: auto && autoAllowed, autoAllowed, afterFolder: !!chatId && !!raw.afterFolder, on: list.filter((c) => c.on).length, total: list.length };
}

/** Turns one connection on or off for a chat, or for the new chat when it has no id yet. */
export async function setChatTool(chatId: string | null, connectionId: string, on: boolean, queries?: QueryClient) {
  if (!chatId) {
    const off = new Set(toolsDraft().off);
    if (on) off.delete(connectionId);
    else off.add(connectionId);
    setToolsDraft({ off });
    return;
  }
  await api.request(chatToolsPath(chatId), { method: "PATCH", body: { connectionId, on } });
  dropHeldTool(chatId, { connectionId });
  queries?.setQueryData<{ list: ChatTool[]; auto: boolean }>(chatToolsKey(chatId), (old) => (old ? { ...old, list: old.list.map((c) => (c.id === connectionId ? { ...c, on } : c)) } : old));
}

/** The dialog that switches each connection, and Auto mode, for this chat. */
export function ToolsChooser({ chatId, open, onOpenChange }: { chatId: string | null; open: boolean; onOpenChange: (open: boolean) => void }) {
  const queries = useQueryClient();
  const features = useCapabilities().data?.features;
  const clusters = !!features?.clusters;
  const devices = !!features?.devices;
  const folders = !!features?.folders;
  const { list, auto, autoAllowed, afterFolder } = useChatTools(chatId);
  // What Auto mode covers can change while a reply runs (it reads a folder), so the list
  // is read again each time it opens.
  useEffect(() => {
    if (open && chatId) void queries.invalidateQueries({ queryKey: chatToolsKey(chatId) });
  }, [open, chatId, queries]);
  // A folder whose changes ask keeps asking in Auto mode. One set to Read has only its
  // three reading tools, so it has no changes to speak of.
  const folderAsks = list.some((c) => c.kind === "folder" && c.confirmActions === true && c.tools > FOLDER_READ_TOOLS);
  const stillAsks = folderAsks ? " Changes in your folders still ask." : "";
  const patch = (fn: (old: { list: ChatTool[]; auto: boolean }) => { list: ChatTool[]; auto: boolean }) =>
    queries.setQueryData<{ list: ChatTool[]; auto: boolean }>(chatToolsKey(chatId), (old) => (old ? fn(old) : old));
  async function switchOne(item: ChatTool) {
    try {
      await setChatTool(chatId, item.id, !item.on, queries);
    } catch (e) {
      toast((e as Error).message);
    }
  }
  async function switchAuto() {
    const next = !auto;
    try {
      if (chatId) {
        await api.request(chatToolsPath(chatId), { method: "PATCH", body: { auto: next } });
        dropHeldTool(chatId, "auto");
        patch((old) => ({ ...old, auto: next }));
      } else setToolsDraft({ auto: next });
    } catch (e) {
      toast((e as Error).message);
    }
  }
  return (
    <FormDialog open={open} onOpenChange={onOpenChange} title="Tools in this chat" description="The model can use the clusters, devices, folders, Globus and MCP servers that are on. Changes apply from the next message.">
      {autoAllowed && (
        <div className="flex items-center gap-3 rounded-md border p-3">
          <Zap className="size-4 shrink-0 text-amber" />
          <div className="min-w-0 grow">
            <h3 className="text-md font-medium">Auto mode</h3>
            <p className="text-sm text-muted-foreground">
              Every tool runs without asking, including ones that submit, apply or delete. For long research runs you won’t be watching.
              {stillAsks}
              {afterFolder && " This chat has read from a folder on your computer, so changes through its other tools ask too."}
            </p>
          </div>
          <Switch checked={auto} onCheckedChange={switchAuto} aria-label="Auto mode" />
        </div>
      )}
      <div className="grid gap-2">
        {list.map((c) => {
          const Icon = KINDS[kindOf(c)]?.icon ?? Link2;
          return (
            <div key={c.id} className="flex items-center gap-3">
              <Icon className="size-4 shrink-0 text-muted-foreground" />
              <div className="min-w-0 grow">
                <h3 className="flex items-center gap-1.5 text-md font-medium">
                  {c.name} {c.shared && <Pill>Shared</Pill>}
                </h3>
                <p className="text-sm text-muted-foreground">{count(c.tools, "tool")}</p>
              </div>
              <Switch checked={c.on} onCheckedChange={() => switchOne(c)} aria-label={`Use ${c.name} in this chat`} />
            </div>
          );
        })}
      </div>
      <FormActions cancel={false}>
        {clusters && (
          <Button variant="ghost" size="sm" asChild>
            <Link href="/clusters">Clusters</Link>
          </Button>
        )}
        {devices && (
          <Button variant="ghost" size="sm" asChild>
            <Link href="/devices">Devices</Link>
          </Button>
        )}
        {folders && (
          <Button variant="ghost" size="sm" asChild>
            <Link href="/folders">Folders</Link>
          </Button>
        )}
        <Button variant="ghost" size="sm" asChild>
          <Link href="/settings/mcp">Connections</Link>
        </Button>
        <Button onClick={() => onOpenChange(false)}>Done</Button>
      </FormActions>
    </FormDialog>
  );
}

/** The composer's Tools button: how many are on, and Auto when it is. Nothing when there are none. */
export function ToolsButton({ chatId, disabled, className }: { chatId: string | null; disabled?: boolean; className?: string }) {
  const [open, setOpen] = useState(false);
  const { on, total, auto } = useChatTools(chatId);
  if (!total) return null;
  return (
    <>
      <Button
        type="button"
        variant="ghost"
        size="sm"
        disabled={disabled}
        onClick={() => setOpen(true)}
        title={`Clusters, devices and MCP servers the model can use in this chat${auto ? ". Auto: tools run without asking" : ""}`}
        aria-label={`Tools: ${on} of ${total} on${auto ? ", Auto mode" : ""}`}
        className={cn(on > 0 && "text-foreground", !on && "text-muted-foreground", className)}
      >
        <Link2 />
        <span className="hidden sm:inline">Tools</span>
        <span className="tabular-nums text-muted-foreground">
          {on}/{total}
        </span>
        {auto && <Pill tone="amber">Auto</Pill>}
      </Button>
      <ToolsChooser chatId={chatId} open={open} onOpenChange={setOpen} />
    </>
  );
}

/** The Tools block of the chat's context panel. */
export function ToolsContextSection({ chatId }: { chatId: string | null }) {
  const [open, setOpen] = useState(false);
  const { list, auto } = useChatTools(chatId);
  if (!list.length) return null;
  return (
    <section className="grid gap-1">
      <Eyebrow>Tools</Eyebrow>
      {auto && <DetailRow label="Auto mode">Runs without asking</DetailRow>}
      {list.map((c) => (
        <DetailRow key={c.id} label={c.name}>
          {c.on ? count(c.tools, "tool") : "Off"}
        </DetailRow>
      ))}
      <Button size="sm" variant="outline" className="mt-1 w-fit" onClick={() => setOpen(true)}>
        <Link2 /> Choose tools
      </Button>
      <ToolsChooser chatId={chatId} open={open} onOpenChange={setOpen} />
    </section>
  );
}
