// What the Paper tab works out for Marp slides on its own: the outline of a deck, the
// images it refers to and which of them may be shown, and the documents the rendered
// deck is shown and printed in. Rendering itself is marp-core's (marp-view.tsx).
//
// The rendered deck is only ever shown in a sandboxed frame without scripts, with a
// policy of its own that allows no network: images come in as data: URLs, read from
// the paper's figure route by the person's own page. The rewriting here is a second
// line, so what the pane lists as left out is what the frame would refuse anyway.

/** How marp-core draws a deck here: raw HTML off, so a deck's own tags show as text;
 *  without its script; emoji as text rather than images from the web; and maths as
 *  SVG, which needs no fonts. */
export const MARP_OPTIONS = { html: false, script: false, emoji: { shortcode: true, unicode: false }, math: "mathjax", minifyCSS: true } as const;

/** One slide as the outline shows it. */
export interface SlideEntry {
  /** From 1, in the order Marp draws them. */
  index: number;
  title: string;
  /** The line the slide starts on, from 1. */
  line: number;
}

const BREAK = /^ {0,3}([-*_])( *\1){2,} *$/;
const FENCE = /^ {0,3}(`{3,}|~{3,})/;
const HEADING = /^ {0,3}(#{1,6})\s+(.*?)\s*#*\s*$/;

/** A heading as a reader sees it: comments, emphasis and links' targets dropped. */
export function plainHeading(text: string): string {
  return text
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/!\[[^\]]*\]\([^)]*\)/g, "")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/(\*\*|__|\*|_|`|~~)(.*?)\1/g, "$2")
    .replace(/\s+/g, " ")
    .trim();
}

/** Where a deck's front matter ends: the line after its closing ---, or 0. */
function frontMatterEnd(lines: string[]): number {
  if (lines[0]?.trim() !== "---") return 0;
  for (let i = 1; i < lines.length; i++) if (/^(---|\.\.\.)\s*$/.test(lines[i]!)) return i + 1;
  return 0;
}

/** The slides of a Marp deck by their first heading ("Slide 3" without one). Slides
 *  break at a rule (---, *** or ___) with a blank line or a slide start before it, as
 *  Markdown reads a rule; a --- right under text underlines a heading instead. */
export function slideOutline(text: string): SlideEntry[] {
  const lines = text.split("\n");
  const start = frontMatterEnd(lines);
  const slides: { line: number; title: string | null }[] = [{ line: start + 1, title: null }];
  let fence: string | null = null;
  for (let i = start; i < lines.length; i++) {
    const line = lines[i]!;
    const opened = FENCE.exec(line);
    if (fence) {
      if (opened && opened[1]![0] === fence[0] && opened[1]!.length >= fence.length) fence = null;
      continue;
    }
    if (opened) {
      fence = opened[1]!;
      continue;
    }
    const previous = i > start ? lines[i - 1]!.trim() : "";
    if (BREAK.test(line) && (previous === "" || i === start)) {
      slides.push({ line: i + 2, title: null });
      continue;
    }
    const heading = HEADING.exec(line);
    const current = slides[slides.length - 1]!;
    if (heading && current.title === null) current.title = plainHeading(heading[2]!) || null;
  }
  // A deck that ends with a break has an empty slide after it, as Marp draws it.
  return slides.map((s, i) => ({ index: i + 1, title: s.title || `Slide ${i + 1}`, line: Math.min(s.line, Math.max(1, lines.length)) }));
}

/** Which slide line `line` (from 1) is on. */
export function slideAt(slides: SlideEntry[], line: number): number {
  let at = 1;
  for (const s of slides) if (s.line <= line) at = s.index;
  return at;
}

const IMAGE = /\.(png|jpe?g|gif|webp|svg)$/i;
// An image as data, the themes' own SVGs among them: shown as an image, an SVG runs
// no script and loads nothing.
const DATA_IMAGE = /^data:image\/(png|jpeg|gif|webp|svg\+xml)[;,]/i;

/** What may become of an image a deck refers to: a file of the paper's folder to read,
 *  an image already in the deck as data, or nothing: a file outside the folder or on
 *  the web, or a file of the folder that a slide cannot show (a PDF, say). */
export type ImageSource = { kind: "file"; path: string } | { kind: "data" } | { kind: "outside" } | { kind: "unshown"; path: string };

/** Where an image a deck names is: inside the paper's folder (`folder`, '' for the top
 *  of the project) counted from the deck's own folder, or not. Remote addresses, paths
 *  from the top (/…) and paths out of the folder are outside. */
export function imageSource(src: string, deckFolder: string, folder: string): ImageSource {
  const raw = src.trim();
  if (DATA_IMAGE.test(raw)) return { kind: "data" };
  if (!raw || /^[a-z][a-z0-9+.-]*:/i.test(raw) || raw.startsWith("/") || raw.startsWith("\\")) return { kind: "outside" };
  let path = raw.split(/[?#]/)[0]!;
  try {
    path = decodeURIComponent(path);
  } catch {
    return { kind: "outside" };
  }
  if (path.includes("\\")) return { kind: "outside" };
  const parts = deckFolder ? deckFolder.split("/") : [];
  for (const part of path.split("/")) {
    if (part === "" || part === ".") continue;
    if (part === "..") {
      if (!parts.length) return { kind: "outside" };
      parts.pop();
    } else if (part.toLowerCase() === ".git") return { kind: "outside" };
    else parts.push(part);
  }
  const full = parts.join("/");
  if (!full) return { kind: "outside" };
  if (folder && !full.startsWith(`${folder}/`)) return { kind: "outside" };
  if (!IMAGE.test(full)) return { kind: "unshown", path: full };
  return { kind: "file", path: full };
}

const URL_IN_CSS = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^)'"]*?))\s*\)/gi;
const IMPORT = /@import\s+[^;]*;?/gi;

/** The images named in rendered HTML (img src, url() in style attributes) and CSS. */
export function imagesOf(html: string, css: string): string[] {
  const found = new Set<string>();
  const doc = new DOMParser().parseFromString(html, "text/html");
  for (const img of doc.querySelectorAll("img[src]")) found.add(img.getAttribute("src")!);
  for (const el of doc.querySelectorAll("[style]")) for (const m of el.getAttribute("style")!.matchAll(URL_IN_CSS)) found.add(m[1] ?? m[2] ?? m[3] ?? "");
  for (const m of css.replace(IMPORT, "").matchAll(URL_IN_CSS)) found.add(m[1] ?? m[2] ?? m[3] ?? "");
  found.delete("");
  return [...found];
}

/** Elements a rendered deck never needs. Marp with raw HTML off makes none of them. */
const DROPPED = "script, iframe, frame, object, embed, link, meta, base, form, input, button, textarea, select, video, audio, source, track, portal";

/** The rendered deck with each image replaced by what `urls` gives it (a data: URL),
 *  or removed, and anything that could run or reach out taken away: scripts and
 *  frames, event attributes, links' targets, and @import rules. */
export function rewriteDeck(html: string, css: string, urls: Map<string, string | null>): { html: string; css: string } {
  const swap = (_: string, a?: string, b?: string, c?: string) => {
    const url = urls.get((a ?? b ?? c ?? "").trim());
    return url ? `url("${url}")` : "none";
  };
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, "text/html");
  for (const el of doc.querySelectorAll(DROPPED)) el.remove();
  for (const el of doc.body.querySelectorAll("*")) {
    for (const attr of [...el.attributes]) {
      const name = attr.name.toLowerCase();
      // data-style is Marp's copy of the deck's own CSS, which its script reads.
      if (name.startsWith("on") || name === "srcset" || name === "formaction" || name === "ping" || name === "data-style") el.removeAttribute(attr.name);
      else if ((name === "href" || name === "xlink:href") && !attr.value.startsWith("#")) {
        // A link's words stay; following it would leave the deck.
        if (el.tagName.toLowerCase() === "a") el.setAttribute("title", attr.value);
        el.removeAttribute(attr.name);
      } else if (name === "style") el.setAttribute("style", attr.value.replace(URL_IN_CSS, swap));
    }
    if (el.tagName.toLowerCase() === "img") {
      const url = urls.get(el.getAttribute("src") || "");
      if (url) el.setAttribute("src", url);
      else el.removeAttribute("src");
    }
  }
  return { html: doc.body.innerHTML, css: css.replace(IMPORT, "").replace(URL_IN_CSS, swap) };
}

/** The size of each slide, from its frame's viewBox. */
export function slideSizes(html: string): { w: number; h: number }[] {
  const out: { w: number; h: number }[] = [];
  for (const m of html.matchAll(/<svg[^>]*data-marpit-svg[^>]*viewBox="0 0 (\d+(?:\.\d+)?) (\d+(?:\.\d+)?)"/g)) out.push({ w: Number(m[1]), h: Number(m[2]) });
  return out;
}

/** The space around and between slides in the pane, in CSS pixels. */
export const GAP = 12;

/** Where each slide starts in the frame and how tall the frame is, for a frame
 *  `width` wide: the frame never scrolls, the pane around it does. */
export function slideTops(sizes: { w: number; h: number }[], width: number): { tops: number[]; height: number } {
  const inner = Math.max(1, width - 2 * GAP);
  const tops: number[] = [];
  let y = GAP;
  for (const s of sizes) {
    tops.push(y);
    y += (inner * s.h) / s.w + GAP;
  }
  return { tops, height: Math.ceil(y) };
}

/** The deck's own policy: nothing from the network, no scripts, images only as data. */
export const DECK_POLICY = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'";

const escapeText = (s: string) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");

/** The document a rendered deck is shown in (`print` false) or printed from: the
 *  deck's HTML and CSS with the policy first. On screen the slides stack at the
 *  frame's width; printed, each is a page of its own size. */
export function deckDocument(html: string, css: string, { print = false, title = "Slides" }: { print?: boolean; title?: string } = {}): string {
  const first = slideSizes(html)[0] ?? { w: 1280, h: 720 };
  const layout = print
    ? `@page{size:${first.w}px ${first.h}px;margin:0}
html,body{margin:0;padding:0;background:#fff}
div.marpit>svg[data-marpit-svg]{display:block;width:100%;height:auto;break-after:page;page-break-after:always}
div.marpit>svg[data-marpit-svg]:last-child{break-after:auto;page-break-after:auto}
@media screen{html,body{background:#525659}body{padding:${GAP}px}div.marpit>svg[data-marpit-svg]{margin:0 auto ${GAP}px;max-width:960px;box-shadow:0 1px 4px rgba(0,0,0,.4)}}`
    : `html,body{margin:0;padding:0;overflow:hidden;background:transparent}
body{padding:${GAP}px ${GAP}px 0}
div.marpit>svg[data-marpit-svg]{display:block;width:100%;height:auto;margin:0 0 ${GAP}px;box-shadow:0 1px 3px rgba(0,0,0,.35)}`;
  // The policy comes before anything that could load.
  return `<!DOCTYPE html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${DECK_POLICY}"><title>${escapeText(title)}</title><style>${css.replace(/<\/style/gi, "<\\/style")}</style><style>${layout}</style></head><body>${html}</body></html>`;
}
