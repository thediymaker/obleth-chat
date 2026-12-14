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
// The most pixels one page's canvas holds (about 32 MiB); a larger zoom is drawn softer.
const MAX_PAGE_PIXELS = 8_000_000;
// How far outside the pane a page is drawn ahead of the reader.
const NEAR = "1000px 0px";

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

  // The document, again for each build. One no longer shown is not read or parsed further.
  useEffect(() => {
    if (!url) return;
    let gone = false;
    let opened: { destroy: () => Promise<void> } | null = null;
    let handed = false;
    const abort = new AbortController();
    place.current = where();
    (async () => {
      try {
        const response = await fetch(url, { credentials: "same-origin", signal: abort.signal });
        if (!response.ok) throw new Error(response.status === 404 ? "There is no PDF yet" : `The PDF could not be read (${response.status})`);
        const data = new Uint8Array(await response.arrayBuffer());
        const lib = await pdfjs();
        if (gone) return;
        const task = lib.getDocument({ data, useWasm: false, useSystemFonts: false, enableXfa: false });
        opened = task;
        const loaded = await task.promise;
        if (gone) return;
        handed = true;
        setError("");
        setDoc(loaded);
        setPages(loaded.numPages);
      } catch (e) {
        if (!gone) setError(e instanceof Error ? e.message : String(e));
      }
    })();
    return () => {
      gone = true;
      abort.abort();
      // A document already shown is closed when the next one replaces it.
      if (!handed) void opened?.destroy();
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

  // Each page holds its place at the pane's width, and only pages in or near view are
  // drawn; one that moves well away gives its canvas back. Then back to where the reader was.
  useEffect(() => {
    if (!doc || !width || !pagesRef.current) return;
    let stop = false;
    const list = pagesRef.current;
    const keep = place.current ?? where();
    const ratio = window.devicePixelRatio || 1;
    const wanted = new Set<number>();
    const drawing = new Map<number, { cancel: () => void }>();
    const drawn = new Set<number>();
    const canvases: HTMLCanvasElement[] = [];
    let observer: IntersectionObserver | null = null;
    const failed = (e: unknown) => {
      if (stop || (e as Error)?.name === "RenderingCancelledException") return;
      setError(e instanceof Error ? e.message : String(e));
    };
    async function draw(n: number) {
      if (drawn.has(n) || drawing.has(n)) return;
      const page = await doc!.getPage(n);
      if (stop || !wanted.has(n) || drawing.has(n) || drawn.has(n)) return;
      const base = page.getViewport({ scale: 1 });
      const scale = ((width - 24) / base.width) * zoom;
      // A sharp page at a large zoom would need tens of MiB; past the budget it is drawn softer.
      const sharp = Math.min(ratio, Math.sqrt(MAX_PAGE_PIXELS / (base.width * scale * base.height * scale)));
      const viewport = page.getViewport({ scale: scale * sharp });
      const canvas = canvases[n - 1]!;
      canvas.width = Math.floor(viewport.width);
      canvas.height = Math.floor(viewport.height);
      const task = page.render({ canvas, viewport });
      drawing.set(n, task);
      try {
        await task.promise;
        if (drawing.get(n) === task) drawn.add(n);
      } finally {
        if (drawing.get(n) === task) drawing.delete(n);
      }
    }
    function release(n: number) {
      drawing.get(n)?.cancel();
      drawing.delete(n);
      drawn.delete(n);
      const canvas = canvases[n - 1];
      if (canvas) canvas.width = canvas.height = 0;
    }
    (async () => {
      const shells: HTMLDivElement[] = [];
      for (let n = 1; n <= doc.numPages; n++) {
        const page = await doc.getPage(n);
        if (stop) return;
        const base = page.getViewport({ scale: 1 });
        const scale = ((width - 24) / base.width) * zoom;
        const canvas = document.createElement("canvas");
        canvas.width = canvas.height = 0;
        canvas.style.width = `${Math.floor(base.width * scale)}px`;
        canvas.style.height = `${Math.floor(base.height * scale)}px`;
        canvas.className = "block bg-white shadow-sm";
        canvas.setAttribute("aria-label", `Page ${n}`);
        const shell = document.createElement("div");
        shell.className = "mx-auto mb-3 w-fit";
        shell.dataset.page = String(n);
        shell.appendChild(canvas);
        shells.push(shell);
        canvases.push(canvas);
      }
      list.replaceChildren(...shells);
      place.current = null;
      const el = scroller.current;
      if (el && keep && shells[keep.page]) {
        const target = shells[keep.page]!;
        el.scrollTop = target.offsetTop + keep.within * target.offsetHeight;
      }
      if (typeof IntersectionObserver === "undefined") {
        for (let n = 1; n <= shells.length && !stop; n++) {
          wanted.add(n);
          await draw(n);
        }
        return;
      }
      observer = new IntersectionObserver(
        (entries) => {
          for (const entry of entries) {
            const n = Number((entry.target as HTMLElement).dataset.page);
            if (entry.isIntersecting) {
              wanted.add(n);
              draw(n).catch(failed);
            } else {
              wanted.delete(n);
              release(n);
            }
          }
        },
        { root: el, rootMargin: NEAR },
      );
      shells.forEach((shell) => observer!.observe(shell));
    })().catch(failed);
    return () => {
      stop = true;
      observer?.disconnect();
      drawing.forEach((task) => task.cancel());
      drawing.clear();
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
