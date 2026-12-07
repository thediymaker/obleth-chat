"use client";

// A built PDF drawn with pdf.js, loaded only on the Paper tab: each page on a canvas
// at the pane's width, with zoom and the page count. A new build keeps the place the
// reader was at. Everything comes from Chat's own origin: the PDF from the API, and
// pdf.js and its worker from the app's own bundle. It is pdf.js's legacy build: the
// modern one calls Map.prototype.getOrInsertComputed, which only the newest browsers
// have, and a browser without it draws no page.

import { Minus, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";

type PdfJs = typeof import("pdfjs-dist/legacy/build/pdf.mjs");
let loading: Promise<PdfJs> | null = null;

/** pdf.js with its worker, once. */
function pdfjs(): Promise<PdfJs> {
  loading ??= import("pdfjs-dist/legacy/build/pdf.mjs").then((lib) => {
    if (!lib.GlobalWorkerOptions.workerPort) {
      lib.GlobalWorkerOptions.workerPort = new Worker(new URL("pdfjs-dist/legacy/build/pdf.worker.min.mjs", import.meta.url), { type: "module" });
    }
    return lib;
  });
  return loading;
}

const ZOOMS = [0.5, 0.75, 1, 1.25, 1.5, 2, 3];

/** Where the reader is: the page at the top of the pane and how far down it. */
interface Place {
  page: number;
  within: number;
}

export function PdfView({ url, version, label, className }: { url: string | null; version: string; label: string; className?: string }) {
  const scroller = useRef<HTMLDivElement>(null);
  const pagesRef = useRef<HTMLDivElement>(null);
  const [pages, setPages] = useState(0);
  const [current, setCurrent] = useState(1);
  const [zoom, setZoom] = useState(1);
  const [width, setWidth] = useState(0);
  const [error, setError] = useState("");
  const [doc, setDoc] = useState<Awaited<ReturnType<PdfJs["getDocument"]>["promise"]> | null>(null);
  const place = useRef<Place | null>(null);

  // The pane's width, as it changes.
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(() => setWidth(Math.floor(el.clientWidth)));
    observer.observe(el);
    setWidth(Math.floor(el.clientWidth));
    return () => observer.disconnect();
  }, []);

  // The document, again for each build.
  useEffect(() => {
    if (!url) return;
    let gone = false;
    let opened: { destroy: () => Promise<void> } | null = null;
    place.current = where();
    (async () => {
      try {
        const response = await fetch(url, { credentials: "same-origin" });
        if (!response.ok) throw new Error(response.status === 404 ? "There is no PDF yet" : `The PDF could not be read (${response.status})`);
        const data = new Uint8Array(await response.arrayBuffer());
        const lib = await pdfjs();
        const task = lib.getDocument({ data, useWasm: false, useSystemFonts: false, enableXfa: false });
        opened = task;
        const loaded = await task.promise;
        if (gone) return;
        setError("");
        setDoc(loaded);
        setPages(loaded.numPages);
      } catch (e) {
        if (!gone) setError(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      gone = true;
      void opened;
    };
  }, [url, version]);

  useEffect(() => () => void doc?.loadingTask.destroy(), [doc]);

  /** The page at the top of the pane, and how far down it the pane is. */
  function where(): Place | null {
    const el = scroller.current;
    const list = pagesRef.current;
    if (!el || !list || !list.children.length) return null;
    const top = el.scrollTop;
    for (let i = 0; i < list.children.length; i++) {
      const page = list.children[i] as HTMLElement;
      if (page.offsetTop + page.offsetHeight > top) return { page: i, within: Math.max(0, (top - page.offsetTop) / Math.max(1, page.offsetHeight)) };
    }
    return null;
  }

  // Each page on a canvas at the pane's width; then back to where the reader was.
  useEffect(() => {
    if (!doc || !width || !pagesRef.current) return;
    let stop = false;
    const list = pagesRef.current;
    const keep = place.current ?? where();
    (async () => {
      const ratio = window.devicePixelRatio || 1;
      const shells: HTMLDivElement[] = [];
      const sizes: { w: number; h: number }[] = [];
      for (let n = 1; n <= doc.numPages; n++) {
        const page = await doc.getPage(n);
        if (stop) return;
        const base = page.getViewport({ scale: 1 });
        const scale = ((width - 24) / base.width) * zoom;
        const viewport = page.getViewport({ scale: scale * ratio });
        const canvas = document.createElement("canvas");
        canvas.width = Math.floor(viewport.width);
        canvas.height = Math.floor(viewport.height);
        canvas.style.width = `${Math.floor(viewport.width / ratio)}px`;
        canvas.style.height = `${Math.floor(viewport.height / ratio)}px`;
        canvas.className = "block bg-white shadow-sm";
        canvas.setAttribute("aria-label", `Page ${n}`);
        const shell = document.createElement("div");
        shell.className = "mx-auto mb-3 w-fit";
        shell.appendChild(canvas);
        shells.push(shell);
        sizes.push({ w: viewport.width / ratio, h: viewport.height / ratio });
        await page.render({ canvas, viewport }).promise;
        if (stop) return;
      }
      list.replaceChildren(...shells);
      place.current = null;
      const el = scroller.current;
      if (el && keep && shells[keep.page]) {
        const target = shells[keep.page]!;
        el.scrollTop = target.offsetTop + keep.within * target.offsetHeight;
      }
    })().catch((e) => !stop && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      stop = true;
    };
  }, [doc, width, zoom]);

  function onScroll() {
    const at = where();
    if (at) setCurrent(at.page + 1);
  }

  const step = (by: number) => setZoom((z) => ZOOMS[Math.min(ZOOMS.length - 1, Math.max(0, ZOOMS.indexOf(z) + by))]!);

  return (
    <div className={cn("flex h-full min-h-0 flex-col", className)} aria-label={label} role="region">
      <div className="flex shrink-0 items-center gap-2 border-b border-line-soft px-2 py-1.5 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">{error || (pages ? `Page ${current} of ${pages}` : "Loading the PDF…")}</span>
        <Button size="icon" variant="ghost" className="size-7" onClick={() => step(-1)} disabled={zoom === ZOOMS[0]} aria-label="Zoom out">
          <Minus />
        </Button>
        <button type="button" className="w-11 text-center tabular-nums hover:text-foreground" onClick={() => setZoom(1)} title="Fit the width">
          {Math.round(zoom * 100)}%
        </button>
        <Button size="icon" variant="ghost" className="size-7" onClick={() => step(1)} disabled={zoom === ZOOMS[ZOOMS.length - 1]} aria-label="Zoom in">
          <Plus />
        </Button>
      </div>
      <div ref={scroller} onScroll={onScroll} className="min-h-0 flex-1 overflow-auto bg-muted px-3 py-3">
        <div ref={pagesRef} />
      </div>
    </div>
  );
}
