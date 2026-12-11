"use client";

// Selecting text in a reply offers Save, Ask about this, Check this and Copy. Save needs
// the Library; Ask and Check aren't offered in someone else's chat, and Check only where
// source checks are on. Check this checks MIN_CHECK to MAX_CHECK characters of a
// finished reply; for any other selection it stays, turned off, with the reason.

import { useQueryClient } from "@tanstack/react-query";
import { Bookmark, Copy, MessageSquare, ShieldCheck } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { toast } from "sonner";
import { messageOf } from "@/components/manage/kit";
import { useChatProjectId } from "@/components/projects/chat-project";
import { api } from "@/lib/api";
import { anchorOf, checksPath, MAX_CHECK, MIN_CHECK, type Check } from "@/lib/chat/checks";
import { copyText } from "@/lib/clipboard";
import { useChat } from "./chat-provider";
import { keepCheck, openCheck } from "./source-checks";

interface Pick {
  text: string;
  index: number;
  left: number;
  top: number;
  /** The selection and the reply's drawn text it is in, to place a check. */
  range: Range;
  root: Element | null;
}

export function SelectionBar() {
  const store = useChat();
  const queries = useQueryClient();
  const [pick, setPick] = useState<Pick | null>(null);
  const [box, setBox] = useState({ width: 360, height: 38 });
  const [busy, setBusy] = useState(false);
  const bar = useRef<HTMLDivElement>(null);
  const project = useChatProjectId(store.shared ? null : (store.active?.id ?? null));
  const library = store.feature("knowledge");
  useEffect(() => {
    const show = () => {
      const sel = window.getSelection(),
        text = sel?.toString().trim();
      const node = sel?.rangeCount ? sel.getRangeAt(0).commonAncestorContainer : null;
      const el = (node?.nodeType === 1 ? (node as Element) : node?.parentElement)?.closest?.("[data-message] [data-answer]");
      const article = el?.closest("[data-message]");
      if (!text || text.length < 3 || !el || !article || article.getAttribute("data-role") !== "assistant") {
        setPick(null);
        return;
      }
      const range = sel!.getRangeAt(0);
      const rect = range.getBoundingClientRect();
      setPick({ text: text.slice(0, 20000), index: Number(article.getAttribute("data-message")), left: rect.left + rect.width / 2, top: rect.top, range: range.cloneRange(), root: el.querySelector(".chat-prose") });
    };
    const later = () => setTimeout(show, 0);
    const onKey = (e: KeyboardEvent) => {
      if (e.shiftKey || e.key === "Escape") later();
    };
    const onDown = (e: MouseEvent) => {
      if (!bar.current?.contains(e.target as Node)) setPick(null);
    };
    document.addEventListener("mouseup", later);
    document.addEventListener("keyup", onKey);
    document.addEventListener("mousedown", onDown);
    return () => {
      document.removeEventListener("mouseup", later);
      document.removeEventListener("keyup", onKey);
      document.removeEventListener("mousedown", onDown);
    };
  }, []);
  // Placed by its own size, which depends on what it offers and on the screen's width.
  useLayoutEffect(() => {
    if (bar.current) setBox({ width: bar.current.offsetWidth, height: bar.current.offsetHeight });
  }, [pick]);
  const chatId = store.active?.id;
  const message = pick ? store.active?.messages?.[pick.index] : undefined;
  const anchor = pick?.root && pick.root.contains(pick.range.commonAncestorContainer) ? anchorOf(pick.root, pick.range) : null;
  const size = anchor ? [...anchor.statement].length : 0;
  // Check this is offered wherever the person may check; the selection decides whether it can.
  const offered = !!chatId && !store.shared && store.feature("sourceCheck");
  const why = !message?.id || !(message.status === "completed" || message.status === "interrupted") ? "A reply can be checked once it has finished." : !anchor ? "Select words within one reply to check them." : size < MIN_CHECK ? `Select at least ${MIN_CHECK} characters to check them.` : size > MAX_CHECK ? `Check up to ${MAX_CHECK.toLocaleString("en-US")} characters at a time; this selection has ${size.toLocaleString("en-US")}.` : null;
  const checkable = offered && !why;
  if (!pick) return null;
  const done = () => {
    setPick(null);
    window.getSelection()?.removeAllRanges();
  };
  const check = async () => {
    if (!anchor || !chatId || !message?.id) return;
    setBusy(true);
    try {
      const r = await api.request<{ check: Check }>(checksPath(chatId), { method: "POST", body: { messageId: message.id, ...anchor } });
      keepCheck(queries, chatId, r.check);
      done();
      openCheck(r.check.id);
    } catch (e) {
      toast(messageOf(e));
    } finally {
      setBusy(false);
    }
  };
  const button = "inline-flex items-center gap-1.5 rounded-md px-2 py-1 whitespace-nowrap hover:bg-accent disabled:opacity-50";
  return (
    <div
      ref={bar}
      role="toolbar"
      aria-label="Selected text"
      onMouseDown={(e) => e.preventDefault()}
      className="fixed z-50 flex max-w-[calc(100vw-16px)] flex-wrap gap-0.5 rounded-lg border bg-popover p-1 text-sm shadow-lg"
      style={{ left: Math.max(8, Math.min(window.innerWidth - box.width - 8, pick.left - box.width / 2)), top: Math.max(8, pick.top - box.height - 6) }}
    >
      {library && (
        <button
          type="button"
          className={button}
          onClick={() => {
            store.saveFromChat({ kind: "excerpt", body: pick.text, title: pick.text.split(/[.\n]/)[0]!.slice(0, 80) }, pick.index, project);
            done();
          }}
        >
          <Bookmark className="size-3.5" /> Save
        </button>
      )}
      {!store.shared && (
        <button
          type="button"
          className={button}
          onClick={() => {
            store.quote(pick.text);
            done();
          }}
        >
          <MessageSquare className="size-3.5" /> Ask about this
        </button>
      )}
      {offered && (
        <button type="button" className={button} disabled={busy || !checkable} aria-describedby={why ? "selection-check-why" : undefined} title={why ?? undefined} onClick={check}>
          <ShieldCheck className="size-3.5" /> Check this
        </button>
      )}
      <button
        type="button"
        className={button}
        onClick={() => {
          void copyText(pick.text);
          done();
        }}
      >
        <Copy className="size-3.5" /> Copy
      </button>
      {offered && why && (
        <p id="selection-check-why" className="w-full px-2 pb-0.5 text-xs text-muted-foreground">
          {why}
        </p>
      )}
    </div>
  );
}
