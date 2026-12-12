"use client";

// Marp slides drawn in the person's browser with marp-core, loaded only on the Paper
// tab, from the deck's text as it is typed. Nothing is built on the server.
//
// The deck is drawn with raw HTML off and without marp-core's script, into a frame
// sandboxed without scripts (an origin of its own) whose document carries a policy
// that loads nothing from the network: its images are read here from the paper's
// figure route, as the signed-in person, and handed in as data: URLs. Images outside
// the paper's folder or on the web, files a slide cannot show (a PDF), and files past
// the first 60 are left out and listed. Without the script, Marp's
// fitting headings and code (<!-- fit -->) keep their size, and Safari's fix for
// scaled slides does not run; the slides still scale to the pane, since each is an
// SVG with a viewBox. Printing uses a second frame of the app's own origin, which the
// page may print, holding only the rendered deck, still without scripts.

import { useQueries } from "@tanstack/react-query";
import { ImageOff, Printer } from "lucide-react";
import { useEffect, useImperativeHandle, useMemo, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { cn } from "@/lib/utils";
import { figureUrl, paperKeys } from "./api";
import { deckDocument, GAP, type ImageSource, imageSource, imagesOf, MARP_OPTIONS, rewriteDeck, slideSizes, slideTops } from "./slides";

type MarpModule = typeof import("@marp-team/marp-core");
type MarpInstance = InstanceType<MarpModule["Marp"]>;
let loading: Promise<MarpInstance> | null = null;

/** marp-core, once, set to draw without raw HTML, scripts or emoji images. */
function marp(): Promise<MarpInstance> {
  loading ??= import("@marp-team/marp-core").then(({ Marp }) => new Marp(MARP_OPTIONS));
  return loading;
}

/** How long typing pauses before the slides are drawn again. */
const DRAW_AFTER = 350;
/** The most files of the folder a deck's frame is given. */
const MAX_IMAGES = 60;

export interface MarpHandle {
  /** Scrolls to a slide, from 1. */
  show(slide: number): void;
  /** Opens the print view, and the browser's print dialog with it. */
  print(): void;
}

interface Props {
  projectId: string;
  paperId: string;
  /** The paper's folder, which images must be in, and the deck's own folder. */
  folder: string;
  deckFolder: string;
  text: string | undefined;
  /** Main now, so images are read again when it moves. */
  mainSha: string;
  title: string;
  className?: string;
  /** Set to what the page may do with the slides, as the editor's handle is (a ref
   *  would not pass through the lazy loading). */
  handle?: React.RefObject<MarpHandle | null>;
}

/** Why a file of the paper's folder is not on a slide. */
export function unshownWhy(path: string): string {
  return /\.pdf$/i.test(path) ? "a PDF, which a slide cannot show: save it as PNG or SVG" : "not an image a slide can show";
}

const TYPES: Record<string, string> = { png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml" };

/** A figure as a data: URL, typed by its name as the figure route serves it. An SVG
 *  shown as an image runs no script. */
async function readFigure(projectId: string, paperId: string, path: string): Promise<string> {
  // A few at a time: each read loads the project's code on the server.
  while (reading >= MAX_READS) await new Promise<void>((go) => waiting.push(go));
  reading++;
  try {
    return await readOne(projectId, paperId, path);
  } finally {
    reading--;
    waiting.shift()?.();
  }
}
const MAX_READS = 4;
let reading = 0;
const waiting: (() => void)[] = [];

async function readOne(projectId: string, paperId: string, path: string): Promise<string> {
  // Read as the PDF is: from the page's own origin, with the person's session.
  const response = await fetch(figureUrl(projectId, paperId, path), { credentials: "same-origin", cache: "no-store" });
  if (!response.ok) throw new Error(`The image could not be read (${response.status})`);
  const bytes = new Uint8Array(await response.arrayBuffer());
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  const type = TYPES[path.split(".").pop()!.toLowerCase()] ?? "application/octet-stream";
  return `data:${type};base64,${btoa(binary)}`;
}

export function MarpView({ projectId, paperId, folder, deckFolder, text, mainSha, title, className, handle }: Props) {
  const [drawn, setDrawn] = useState<{ html: string; css: string; text: string } | null>(null);
  const [error, setError] = useState("");
  const [width, setWidth] = useState(0);
  const [current, setCurrent] = useState(1);
  const [printing, setPrinting] = useState(false);
  const scroller = useRef<HTMLDivElement>(null);

  // Drawn again a moment after typing stops.
  useEffect(() => {
    if (text === undefined) return;
    let gone = false;
    const timer = setTimeout(() => {
      marp()
        .then((m) => {
          if (gone) return;
          const { html, css } = m.render(text);
          setDrawn({ html, css, text });
          setError("");
        })
        .catch((e) => !gone && setError(e instanceof Error ? e.message : String(e)));
    }, DRAW_AFTER);
    return () => {
      gone = true;
      clearTimeout(timer);
    };
  }, [text]);

  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const observer = new ResizeObserver(() => setWidth(Math.floor(el.clientWidth)));
    observer.observe(el);
    setWidth(Math.floor(el.clientWidth));
    return () => observer.disconnect();
  }, []);

  // The images the deck names, and which of them are the paper's own.
  // Files past the first MAX_IMAGES are not read, and are listed; images in the deck
  // as data (the themes' own among them) are not counted.
  const { images, beyond } = useMemo(() => {
    const images: { src: string; source: ImageSource }[] = [];
    const beyond: string[] = [];
    let files = 0;
    for (const src of drawn ? imagesOf(drawn.html, drawn.css) : []) {
      const source = imageSource(src, deckFolder, folder);
      if (source.kind === "file" && ++files > MAX_IMAGES) beyond.push(src);
      else images.push({ src, source });
    }
    return { images, beyond };
  }, [drawn, deckFolder, folder]);
  const files = [...new Set(images.flatMap((i) => (i.source.kind === "file" ? [i.source.path] : [])))];
  const read = useQueries({
    queries: files.map((path) => ({
      queryKey: [...paperKeys.figure(projectId, paperId, path), mainSha],
      queryFn: () => readFigure(projectId, paperId, path),
      staleTime: Infinity,
      retry: false,
    })),
  });
  const byPath = new Map(files.map((path, i) => [path, read[i]!] as const));
  const pending = read.filter((q) => q.isPending).length;
  const urls = new Map<string, string | null>();
  const leftOut: { src: string; why: string }[] = [];
  for (const { src, source } of images) {
    if (source.kind === "data") urls.set(src, src);
    else if (source.kind === "outside") {
      urls.set(src, null);
      leftOut.push({ src, why: /^[a-z][a-z0-9+.-]*:/i.test(src) ? "on the web" : "outside the folder" });
    } else if (source.kind === "unshown") {
      urls.set(src, null);
      leftOut.push({ src, why: unshownWhy(source.path) });
    } else {
      const q = byPath.get(source.path);
      urls.set(src, q?.data ?? null);
      if (q?.isError) leftOut.push({ src, why: "not in the project's code" });
    }
  }
  for (const src of beyond) {
    urls.set(src, null);
    leftOut.push({ src, why: `past the ${MAX_IMAGES} images a deck shows` });
  }
  const urlKey = [...urls].map(([k, v]) => `${k}=${v ? v.length : 0}`).join("|");
  const deck = useMemo(() => (drawn ? rewriteDeck(drawn.html, drawn.css, urls) : null), [drawn, urlKey]); // eslint-disable-line react-hooks/exhaustive-deps
  const doc = useMemo(() => (deck ? deckDocument(deck.html, deck.css, { title }) : ""), [deck, title]);
  const sizes = useMemo(() => (deck ? slideSizes(deck.html) : []), [deck]);
  const { tops, height } = slideTops(sizes, width);

  const wanted = useRef<number | null>(null);
  useEffect(() => {
    const slide = wanted.current;
    const top = slide ? tops[slide - 1] : undefined;
    if (!slide || top === undefined || !scroller.current) return;
    wanted.current = null;
    setCurrent(slide);
    scroller.current.scrollTo({ top: Math.max(0, top - GAP) });
  }, [tops.length, height]); // eslint-disable-line react-hooks/exhaustive-deps

  useImperativeHandle(
    handle,
    () => ({
      show(slide) {
        const top = tops[slide - 1];
        // Asked for before the slides are drawn: shown once they are.
        wanted.current = top === undefined ? slide : null;
        if (top === undefined || !scroller.current) return;
        setCurrent(slide);
        // At once: a smooth scroll is cut short when the editor scrolls the page to
        // the same line.
        scroller.current.scrollTo({ top: Math.max(0, top - GAP) });
      },
      print: () => setPrinting(true),
    }),
    [tops],
  );

  function onScroll() {
    const el = scroller.current;
    if (!el) return;
    // The slide a third of the way down the pane, so the last ones count once the
    // pane is at its end.
    const mark = el.scrollTop + el.clientHeight / 3;
    let at = 1;
    tops.forEach((t, i) => {
      if (t <= mark) at = i + 1;
    });
    setCurrent(at);
  }

  return (
    <div className={cn("flex h-full min-h-0 flex-col", className)} role="region" aria-label="Slides">
      <div className="flex shrink-0 items-center gap-2 border-b border-line-soft px-2 py-1 text-xs text-muted-foreground">
        <span className="min-w-0 flex-1 truncate">{error ? `The slides could not be drawn: ${error}` : sizes.length ? `Slide ${Math.min(current, sizes.length)} of ${sizes.length}` : "Drawing the slides…"}</span>
        <Button size="sm" variant="ghost" className="h-7 shrink-0 px-2" onClick={() => setPrinting(true)} disabled={!deck}>
          <Printer /> Print or save as PDF
        </Button>
      </div>
      {(leftOut.length > 0 || pending > 0) && (
        <div className="grid shrink-0 gap-0.5 border-b border-line-soft bg-muted/40 px-2.5 py-1.5 text-xs text-muted-foreground">
          {pending > 0 && <p>Reading {pending === 1 ? "1 image" : `${pending} images`}…</p>}
          {leftOut.length > 0 && (
            <details>
              <summary className="cursor-pointer">
                <ImageOff className="mr-1 inline size-3.5 align-[-2px]" />
                {leftOut.length === 1 ? "1 image is left out" : `${leftOut.length} images are left out`}: slides show PNG, JPEG, GIF, WebP and SVG images from the paper's folder, at most {MAX_IMAGES}
              </summary>
              <ul className="mt-1 grid grid-cols-[minmax(0,1fr)] gap-0.5">
                {leftOut.map((l) => (
                  <li key={l.src} className="flex min-w-0 gap-2">
                    <span className="min-w-0 flex-1 truncate font-mono" title={l.src}>
                      {l.src}
                    </span>
                    <span className="max-w-[60%] shrink-0 text-right">{l.why}</span>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </div>
      )}
      <div ref={scroller} onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto bg-muted">
        {doc && width > 0 && (
          <iframe
            // No scripts, no forms, no popups, an origin of its own; the document's own
            // policy keeps it off the network.
            sandbox=""
            srcDoc={doc}
            title={`Slides of ${title}`}
            referrerPolicy="no-referrer"
            className="block w-full border-0"
            // Light like the slides' document, so the frame stays see-through on a
            // dark page rather than painted white.
            style={{ height, colorScheme: "light" }}
            data-testid="marp-frame"
          />
        )}
      </div>
      {deck && <PrintView open={printing} onOpenChange={setPrinting} html={deck.html} css={deck.css} title={title} ready={drawn?.text === text && pending === 0} />}
    </div>
  );
}

/** The rendered deck, one slide a page, in a frame of the app's own origin so the page
 *  can open the browser's print dialog for it; the frame runs no scripts and its
 *  document loads nothing. */
function PrintView({ open, onOpenChange, html, css, title, ready }: { open: boolean; onOpenChange: (open: boolean) => void; html: string; css: string; title: string; ready: boolean }) {
  const frame = useRef<HTMLIFrameElement>(null);
  // The browser's print dialog has opened once for this opening of the view.
  const [printed, setPrinted] = useState(false);
  const doc = useMemo(() => deckDocument(html, css, { print: true, title }), [html, css, title]);
  const printNow = () => {
    try {
      frame.current?.contentWindow?.print();
    } catch {
      // A browser that will not print a frame still shows the deck to print from.
    }
  };
  useEffect(() => {
    if (!open) setPrinted(false);
  }, [open]);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="flex h-[90dvh] max-w-[min(64rem,96vw)] flex-col gap-3 sm:max-w-[min(64rem,96vw)]">
        <DialogHeader>
          <DialogTitle className="truncate">Print or save as PDF</DialogTitle>
          <DialogDescription>{ready ? "One slide a page. In the print dialog, choose Save as PDF for a file." : "Still getting the slides ready: drawing the latest text and reading its images. Printing opens once they are."}</DialogDescription>
        </DialogHeader>
        {/* Only the deck as the text now reads, with its images, is printed. */}
        {ready ? (
          <iframe
            ref={frame}
            // Its own origin's, so the page may print it; still no scripts.
            sandbox="allow-same-origin allow-modals"
            srcDoc={doc}
            title={`Slides of ${title}, to print`}
            referrerPolicy="no-referrer"
            className="min-h-0 w-full flex-1 rounded-md border bg-muted"
            style={{ colorScheme: "light" }}
            onLoad={() => {
              if (!printed) {
                setPrinted(true);
                printNow();
              }
            }}
            data-testid="marp-print"
          />
        ) : (
          <div role="status" className="grid min-h-0 flex-1 place-items-center rounded-md border bg-muted text-sm text-muted-foreground">
            Getting the slides ready…
          </div>
        )}
        <div className="flex flex-wrap justify-end gap-2">
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Close
          </Button>
          <Button onClick={printNow} disabled={!ready}>
            <Printer /> Print
          </Button>
        </div>
      </DialogContent>
    </Dialog>
  );
}
