"use client";

// The workspace's Console tab: what the app in the preview logs, its uncaught errors
// and the files it fails to load, as the browser's own developer tools would show
// them. The preview frame passes them here (see lib/workspace/console.ts); the model
// reads the same with check_preview. Text is only ever shown as text.

import { ScrollText, Trash2 } from "lucide-react";
import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { useChatStore } from "@/components/chat/chat-provider";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { CONSOLE_LEVELS, type ConsoleLevel, type ConsoleLine, type PreviewConsole } from "@/lib/workspace/console";
import { PaneNote } from "./pane-note";

const LEVEL_NAMES: Record<ConsoleLevel, string> = { error: "Errors", warning: "Warnings", info: "Info", log: "Logs", debug: "Debug" };
const LEVEL_LABELS: Record<ConsoleLevel, string> = { error: "error", warning: "warning", info: "info", log: "log", debug: "debug" };
// Coloured as browsers' developer tools colour them: errors red, warnings amber.
const LEVEL_ROWS: Record<ConsoleLevel, string> = {
  error: "bg-destructive/10 text-destructive-foreground",
  warning: "bg-amber/10 text-amber",
  info: "text-blue",
  log: "text-foreground",
  debug: "text-muted-foreground",
};

function useConsole(conversationId: string): PreviewConsole {
  const log = useChatStore().workspace.console(conversationId);
  useSyncExternalStore(log.subscribe, log.getVersion, log.getVersion);
  return log;
}

const time = (at: number) => {
  const d = new Date(at);
  const two = (n: number) => String(n).padStart(2, "0");
  return `${two(d.getHours())}:${two(d.getMinutes())}:${two(d.getSeconds())}.${String(d.getMilliseconds()).padStart(3, "0")}`;
};

/** The tab's name, with how many errors the preview logged. */
export function ConsoleTabLabel({ conversationId }: { conversationId: string }) {
  const log = useConsole(conversationId);
  return (
    <>
      Console
      {log.errors > 0 && (
        <span className="ml-1 rounded-full bg-destructive/15 px-1.5 text-2xs leading-4 font-medium text-destructive-foreground" aria-label={`${log.errors} error${log.errors === 1 ? "" : "s"}`}>
          {log.errors > 999 ? "999+" : log.errors}
        </span>
      )}
    </>
  );
}

function Line({ line }: { line: ConsoleLine }) {
  if (line.kind === "page")
    return (
      <div role="separator" className="flex items-center gap-2 px-3 py-1 text-2xs tracking-wider text-faint uppercase">
        <span className="h-px flex-1 bg-line-soft" />
        Page loaded · {time(line.at)}
        <span className="h-px flex-1 bg-line-soft" />
      </div>
    );
  return (
    <div className={cn("flex items-start gap-2 border-b border-line-soft px-3 py-0.5", LEVEL_ROWS[line.level])} data-level={line.level}>
      <time className="shrink-0 text-faint tabular-nums" dateTime={new Date(line.at).toISOString()}>
        {time(line.at)}
      </time>
      <span className="w-14 shrink-0 opacity-80">{LEVEL_LABELS[line.level]}</span>
      <span className="min-w-0 flex-1 break-words whitespace-pre-wrap">{line.text}</span>
      {line.count > 1 && (
        <span className="shrink-0 rounded-full bg-secondary px-1.5 text-2xs leading-4 text-text-2 tabular-nums" title={`Logged ${line.count} times in a row`}>
          {line.count}
        </span>
      )}
    </div>
  );
}

export function ConsoleTab({ conversationId }: { conversationId: string }) {
  const log = useConsole(conversationId);
  const [hidden, setHidden] = useState<ReadonlySet<ConsoleLevel>>(new Set());
  const list = useRef<HTMLDivElement>(null);
  // Follows new lines unless the person scrolled up to read.
  const following = useRef(true);
  const version = log.getVersion();
  useLayoutEffect(() => {
    const el = list.current;
    if (el && following.current) el.scrollTop = el.scrollHeight;
  }, [version, hidden]);
  const shown = log.lines.filter((line) => line.kind === "page" || !hidden.has(line.level));
  const toggle = (level: ConsoleLevel) =>
    setHidden((old) => {
      const next = new Set(old);
      if (next.has(level)) next.delete(level);
      else next.add(level);
      return next;
    });
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex h-9 shrink-0 items-center gap-1 border-b px-2 text-xs" role="toolbar" aria-label="Console">
        {CONSOLE_LEVELS.map((level) => (
          <Button
            key={level}
            variant="ghost"
            size="xs"
            aria-pressed={!hidden.has(level)}
            aria-label={level === "error" && log.errors > 0 ? `${LEVEL_NAMES[level]} (${log.errors})` : undefined}
            className={cn(hidden.has(level) && "text-faint line-through")}
            onClick={() => toggle(level)}
          >
            {LEVEL_NAMES[level]}
            {level === "error" && log.errors > 0 && <span className="tabular-nums">{log.errors}</span>}
          </Button>
        ))}
        <Button variant="ghost" size="xs" className="ml-auto" disabled={!log.lines.length} onClick={() => log.clear()} title="Clear the console, here and what the assistant can read">
          <Trash2 /> Clear
        </Button>
      </div>
      {log.lines.length ? (
        <div
          ref={list}
          role="log"
          aria-label="Preview console"
          className="min-h-0 flex-1 overflow-auto bg-code py-1 font-mono text-[12px] leading-relaxed"
          onScroll={(event) => {
            const el = event.currentTarget;
            following.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
          }}
        >
          {shown.map((line) => (
            <Line key={line.id} line={line} />
          ))}
        </div>
      ) : (
        <PaneNote icon={ScrollText} title="Nothing logged yet">
          What the app in the preview logs shows here: its errors, warnings and messages, and files it could not load. The assistant can read them too.
        </PaneNote>
      )}
    </div>
  );
}
