"use client";

// A file or folder on Globus as a field: what is chosen, and a dialog that finds the
// collection, opens its folders as the person, and picks the file or folder.

import { File, Folder, X } from "lucide-react";
import { useState } from "react";
import { Entries, PickCollection, Trouble, useFolder } from "@/components/chat/globus-folder";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { entryPath, type GlobusCollection } from "@/lib/chat/globus-folder";
import { isPlace, type Place, type PlaceRef } from "./model";

export type PlaceKind = "file" | "folder" | "either";

export function PlaceDialog({ kind, start, onClose, onChoose }: { kind: PlaceKind; start?: Place; onClose: () => void; onChoose: (place: Place) => void }) {
  const [collection, setCollection] = useState<Pick<GlobusCollection, "id" | "name"> | null>(null);
  const at = useFolder(null);
  const folder = collection && at.folder?.collection.id === collection.id ? at.folder : null;
  const open = (c: Pick<GlobusCollection, "id" | "name">, path = "") => {
    setCollection(c);
    void at.ask(c.id, path, false);
  };
  const choose = (path: string) => folder && onChoose({ collection: folder.collection.id, path, name: folder.collection.name });
  const wanted = kind === "either" ? "a file or folder" : `a ${kind}`;
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90dvh] grid-cols-[minmax(0,1fr)] overflow-y-auto sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>Choose {wanted}</DialogTitle>
          <DialogDescription>
            {!collection ? "Pick the Globus collection it is on." : kind === "folder" ? "Open the folder, then choose it." : kind === "file" ? "Click the file." : "Click a file, or open a folder and choose it."}
          </DialogDescription>
        </DialogHeader>
        {!collection ? (
          <>
            {start && (
              <Button variant="outline" size="sm" className="justify-self-start" onClick={() => open({ id: start.collection, name: start.name || "Globus" }, start.path.replace(/[^/]*$/, ""))}>
                <Folder /> Open where the current one is
              </Button>
            )}
            <PickCollection onPick={(c) => open(c)} />
          </>
        ) : (
          <div className="grid min-w-0 gap-2.5">
            <div className="flex min-w-0 items-center gap-2">
              <strong className="min-w-0 truncate text-sm font-medium">{collection.name}</strong>
              <Button variant="ghost" size="xs" onClick={() => setCollection(null)}>
                Change
              </Button>
            </div>
            <Trouble at={at} />
            {folder ? <Entries at={at} onChoose={kind === "folder" ? undefined : (file) => choose(entryPath(folder.path, file))} /> : at.busy && <p className="text-sm text-muted-foreground">Opening…</p>}
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            Cancel
          </Button>
          {kind !== "file" && (
            <Button disabled={!folder || at.busy} onClick={() => choose(folder!.path)}>
              Choose this folder
            </Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function Chosen({ place, onClear }: { place: Place; onClear: () => void }) {
  const Icon = place.path.endsWith("/") ? Folder : File;
  return (
    <div className="flex min-w-0 items-center gap-2.5 rounded-md border px-2.5 py-1.5">
      <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
      <span className="grid min-w-0 flex-1">
        <span className="font-mono text-xs break-all">{place.path}</span>
        {place.name && <span className="truncate text-xs text-muted-foreground">{place.name}</span>}
      </span>
      <Button type="button" variant="ghost" size="icon-sm" aria-label="Clear" title="Clear" onClick={onClear}>
        <X />
      </Button>
    </div>
  );
}

/** An input of the app that is a file or folder. */
export function PlaceInput({ id, kind, value, onChange }: { id: string; kind: "file" | "folder"; value: Place | undefined; onChange: (value: Place | undefined) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="grid gap-1.5">
      {value && <Chosen place={value} onClear={() => onChange(undefined)} />}
      <Button id={id} type="button" variant="outline" size="sm" className="justify-self-start" onClick={() => setOpen(true)}>
        {kind === "folder" ? <Folder /> : <File />} {value ? "Choose another" : `Choose a ${kind}`}
      </Button>
      {open && (
        <PlaceDialog
          kind={kind}
          start={value}
          onClose={() => setOpen(false)}
          onChoose={(place) => {
            onChange(place);
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}

/** Folders to allow, picked one after the other. */
export function FolderList({ id, value, onChange }: { id: string; value: Place[]; onChange: (value: Place[]) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="grid gap-1.5">
      {value.map((place, i) => (
        <Chosen key={`${place.collection}${place.path}`} place={place} onClear={() => onChange(value.filter((_, j) => j !== i))} />
      ))}
      <Button id={id} type="button" variant="outline" size="sm" className="justify-self-start" onClick={() => setOpen(true)}>
        <Folder /> Add a folder
      </Button>
      {open && (
        <PlaceDialog
          kind="folder"
          onClose={() => setOpen(false)}
          onChoose={(place) => {
            onChange([...value.filter((p) => p.collection !== place.collection || p.path !== place.path), place]);
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}

/** A step's file or folder: a reference to an input or an earlier step, or one chosen for good. */
export function PlaceRefField({ id, kind, value, placeholder, onChange }: { id: string; kind: PlaceKind; value: PlaceRef; placeholder?: string; onChange: (value: PlaceRef) => void }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="grid gap-1.5">
      {isPlace(value) ? (
        <Chosen place={value} onClear={() => onChange("")} />
      ) : (
        <div className="flex gap-1.5">
          <Input id={id} value={typeof value === "string" ? value : JSON.stringify(value)} placeholder={placeholder ?? "{{inputs.data}}"} className="font-mono text-sm" onChange={(e) => onChange(e.target.value)} />
          <Button type="button" variant="outline" onClick={() => setOpen(true)}>
            Choose…
          </Button>
        </div>
      )}
      {open && (
        <PlaceDialog
          kind={kind}
          onClose={() => setOpen(false)}
          onChoose={(place) => {
            onChange(place);
            setOpen(false);
          }}
        />
      )}
    </div>
  );
}
