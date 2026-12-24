"use client";

// The folder-request card at the end of a reply: the model asked for a folder on the
// person's computer ("This needs a folder on your computer": Not now, or Add folder,
// which opens the browser's folder picker, names the folder, and tells the model to
// go ahead). Rendered after the browser and device cards of every assistant message.

import { FolderOpen } from "lucide-react";
import { useState } from "react";
import { useChat } from "@/components/chat/chat-provider";
import { HeldFollowUp } from "@/components/chat/question-cards";
import { AddFolderDialog, pickFolder } from "@/components/folders/folders-page";
import { Button } from "@/components/ui/button";
import type { Message } from "@/lib/chat/types";
import { UNSUPPORTED } from "@/lib/folders/support";

const keyOf = (m: Message, index: number) => m.id || `message-${index}`;

export function FolderRequestCard({ m, index, isLast, streaming }: { m: Message; index: number; isLast: boolean; streaming: boolean }) {
  const store = useChat();
  const [picked, setPicked] = useState<FileSystemDirectoryHandle | null>(null);
  // The chat the folder was asked for in: its follow-up goes there and nowhere else.
  const [chat, setChat] = useState("");
  if (m.role !== "assistant") return null;
  const request = (Array.isArray(m.activity) ? m.activity : []).find((e) => e.kind === "folder-request");
  if (!request) return null;
  const bridge = store.folders;
  const key = keyOf(m, index);
  const offer = bridge.offer(key);
  const open = isLast && m.status === "completed" && !streaming;
  const name = String(request.name || "").trim();

  if (store.heldFollowUps.has(`${key}:folder`))
    return (
      <HeldFollowUp icon={FolderOpen} k={`${key}:folder`}>
        <p>
          <strong className="font-medium">Folder</strong> Added for your chats.
        </p>
      </HeldFollowUp>
    );
  if (offer === "done")
    return (
      <div className="mt-3 flex gap-2.5 rounded-lg border px-3 py-2.5 text-md">
        <FolderOpen className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        <p>
          <strong className="font-medium">Folder</strong> Added for your chats.
        </p>
      </div>
    );
  if (!open || offer === "dismissed")
    return (
      <div className="mt-3 flex gap-2.5 rounded-lg border px-3 py-2.5 text-md">
        <FolderOpen className="mt-0.5 size-4 shrink-0 text-muted-foreground" />
        <div className="grid min-w-0 flex-1 gap-1">
          <p>
            <strong className="font-medium">Folder</strong> {request.reason || "Asked for a folder on your computer."}
          </p>
          {offer === "dismissed" && <p className="text-faint">Not added. Add it under Compute › Folders whenever you want it.</p>}
        </div>
      </div>
    );
  const busy = offer === "busy";
  const support = bridge.support();
  const supported = support === "ok";
  return (
    <>
      <section className="mt-3 flex flex-wrap gap-3 rounded-lg border bg-card p-3" aria-label="Add a folder">
        <span className="flex size-8 shrink-0 items-center justify-center rounded-md bg-secondary">
          <FolderOpen className="size-4" />
        </span>
        <div className="min-w-0 flex-1 basis-56">
          <strong className="text-md font-semibold">This needs a folder on your computer</strong>
          <div className="grid gap-1 text-md text-text-2">
            <p>{request.reason || "A folder on this computer, opened through this browser."}</p>
            {!supported && <p className="text-amber">{UNSUPPORTED[support]}</p>}
          </div>
        </div>
        <div className="flex items-start gap-1.5 self-end">
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => bridge.setOffer(key, "dismissed")}>
            Not now
          </Button>
          <Button
            size="sm"
            disabled={busy || !supported}
            onClick={async () => {
              setChat(store.active?.id || "");
              bridge.setOffer(key, "busy");
              const handle = await pickFolder(bridge);
              if (handle) setPicked(handle);
              else bridge.setOffer(key, null);
            }}
          >
            {busy ? "Adding…" : "Add folder"}
          </Button>
        </div>
      </section>
      <AddFolderDialog
        picked={picked}
        suggested={name || undefined}
        onClose={() => {
          setPicked(null);
          if (bridge.offer(key) === "busy") bridge.setOffer(key, null);
        }}
        onAdded={(item) =>
          store.run(async () => {
            setPicked(null);
            bridge.setOffer(key, "done");
            if (isLast && chat) await store.followUp(`${key}:folder`, chat, `${item.name} is added. Go ahead.`);
          })
        }
      />
    </>
  );
}
