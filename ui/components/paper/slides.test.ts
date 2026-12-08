import { Marp } from "@marp-team/marp-core";
import { describe, expect, it } from "vitest";
import { DECK_POLICY, deckDocument, imageSource, imagesOf, MARP_OPTIONS, rewriteDeck, slideAt, slideOutline, slideSizes, slideTops } from "./slides";

const DECK = `---
marp: true
theme: default
---

<!-- _class: lead -->

# Decode throughput

Ana, December 2026

---

## What was **measured**

A line
---

\`\`\`
---
# not a slide
\`\`\`

---

No heading here.

---
`;

describe("the outline of a Marp deck", () => {
  it("lists slides by their first heading, from the line each starts on", () => {
    const slides = slideOutline(DECK);
    expect(slides).toEqual([
      { index: 1, title: "Decode throughput", line: 5 },
      { index: 2, title: "What was measured", line: 13 },
      { index: 3, title: "Slide 3", line: 25 },
      { index: 4, title: "Slide 4", line: 29 },
    ]);
    // As many as Marp draws.
    expect(slideSizes(new Marp(MARP_OPTIONS).render(DECK).html)).toHaveLength(4);
    expect(slideAt(slides, 1)).toBe(1);
    expect(slideAt(slides, 20)).toBe(2);
    expect(slideAt(slides, 26)).toBe(3);
  });

  it("keeps a long title whole, for the outline to shorten on screen", () => {
    const long = `# ${"Throughput of batched decoding on one node ".repeat(4).trim()}`;
    expect(slideOutline(long)[0]!.title).toHaveLength(long.length - 2);
  });
});

describe("which images a deck may show", () => {
  it("reads only files of the paper's folder, counted from the deck's own", () => {
    expect(imageSource("figures/plot.png", "slides", "slides")).toEqual({ kind: "file", path: "slides/figures/plot.png" });
    expect(imageSource("./figures/a%20b.svg?x=1", "slides/talk", "slides")).toEqual({ kind: "file", path: "slides/talk/figures/a b.svg" });
    expect(imageSource("../figures/plot.png", "slides/talk", "slides")).toEqual({ kind: "file", path: "slides/figures/plot.png" });
    expect(imageSource("data:image/png;base64,AAAA", "slides", "slides")).toEqual({ kind: "data" });
    expect(imageSource('data:image/svg+xml;utf8,<svg xmlns="http://www.w3.org/2000/svg"/>', "slides", "slides")).toEqual({ kind: "data" });
    for (const outside of [
      "../paper/plot.png",
      "../../etc/passwd.png",
      "/slides/figures/plot.png",
      "https://example.com/plot.png",
      "//example.com/plot.png",
      "file:///etc/plot.png",
      "data:text/html;base64,AAAA",
      "javascript:alert(1)",
      ".git/x.png",
      "figures\\plot.png",
      "%2e%2e/%2e%2e/x.png",
    ])
      expect(imageSource(outside, "slides", "slides"), outside).toEqual({ kind: "outside" });
    // A file of the folder a slide cannot show is its own case, so it can be named.
    expect(imageSource("figures/plot.pdf", "slides", "slides")).toEqual({ kind: "unshown", path: "slides/figures/plot.pdf" });
    expect(imageSource("figures/notes.txt", "slides", "slides")).toEqual({ kind: "unshown", path: "slides/figures/notes.txt" });
    expect(imageSource("figures/anim.gif", "slides", "slides")).toEqual({ kind: "file", path: "slides/figures/anim.gif" });
    expect(imageSource("figures/photo.webp", "slides", "slides")).toEqual({ kind: "file", path: "slides/figures/photo.webp" });
    // A deck at the top of the project may show any image of it.
    expect(imageSource("docs/plot.png", "", "")).toEqual({ kind: "file", path: "docs/plot.png" });
  });
});

/** A deck that tries everything a frame must not do. */
const HOSTILE = `---
marp: true
theme: gaia
style: |
  @import url("https://fonts.example.com/remote.css");
  @font-face { font-family: Remote; src: url("https://fonts.example.com/remote.woff2"); }
  section { font-family: Remote; background-image: url("https://example.com/tracker.png"); }
---

# Hello <script>alert("deck")</script>

<img src="x" onerror="alert('img')">

<iframe src="https://example.com"></iframe>

![](https://example.com/remote.png)

![](../../outside.png)

![bg right](figures/bg.png)

![w:300](figures/plot.png)

[a link](https://example.com/away)

$$x^2$$
`;

const PNG = "data:image/png;base64,iVBORw0KGgo=";

describe("the frame a Marp deck is shown in", () => {
  const { html, css } = new Marp(MARP_OPTIONS).render(HOSTILE);
  const urls = new Map<string, string | null>();
  for (const src of imagesOf(html, css)) {
    const source = imageSource(src, "slides", "slides");
    urls.set(src, source.kind === "file" ? PNG : source.kind === "data" ? src : null);
  }
  const deck = rewriteDeck(html, css, urls);
  const doc = deckDocument(deck.html, deck.css, { title: "Decode throughput" });

  it("finds every image the deck names, and only the folder's are given", () => {
    const named = imagesOf(html, css);
    expect(named).toEqual(expect.arrayContaining(["https://example.com/remote.png", "../../outside.png", "figures/bg.png", "figures/plot.png", "https://example.com/tracker.png"]));
    expect(
      [...urls]
        .filter(([, url]) => url)
        .map(([src]) => src)
        .sort(),
    ).toEqual(["figures/bg.png", "figures/plot.png"]);
  });

  it("holds nothing that runs and nothing from the network", () => {
    // Raw HTML is off: the deck's own tags are text on the slide.
    expect(html).not.toMatch(/<script|<iframe|<img[^>]*onerror/i);
    expect(html).toContain("&lt;script&gt;");
    const page = new DOMParser().parseFromString(doc, "text/html");
    expect(page.querySelectorAll("script, iframe, object, embed, link, base, form, meta:not([charset]):not([http-equiv])")).toHaveLength(0);
    const loads: string[] = [];
    for (const el of page.querySelectorAll("*")) {
      for (const attr of el.attributes) {
        expect(attr.name.startsWith("on"), `${el.tagName} ${attr.name}`).toBe(false);
        if (["src", "href", "xlink:href", "srcset", "poster", "background"].includes(attr.name)) loads.push(attr.value);
        if (attr.name === "style") for (const m of attr.value.matchAll(/url\(([^)]*)\)/g)) loads.push(m[1]!);
      }
    }
    for (const style of page.querySelectorAll("style")) {
      expect(style.textContent).not.toMatch(/@import/i);
      for (const m of style.textContent!.matchAll(/url\(([^)]*)\)/g)) loads.push(m[1]!);
    }
    // Everything that would load is an image handed in as data.
    expect(loads.length).toBeGreaterThan(0);
    for (const url of loads) expect(url.replace(/^["']/, ""), url).toMatch(/^data:image\/(png;base64,|svg\+xml[;,])|^#/);
    expect(doc).not.toContain("outside.png");
    expect(deck.html).toContain(`src="${PNG}"`);
    expect(deck.html).toContain(`url(&quot;${PNG}&quot;)`);
    // A link keeps its words and loses where it goes.
    expect(deck.html).toMatch(/<a title="https:\/\/example.com\/away">a link<\/a>/);
    // Maths is drawn as SVG.
    expect(deck.html).toContain("<mjx-container");
  });

  it("puts its policy before anything that could load", () => {
    expect(DECK_POLICY).toBe("default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'");
    expect(doc.indexOf(`<meta http-equiv="Content-Security-Policy" content="${DECK_POLICY}">`)).toBeLessThan(doc.indexOf("<style"));
    expect(doc.indexOf("Content-Security-Policy")).toBeLessThan(doc.indexOf("<title"));
    // A deck's CSS cannot close the style element it is put in.
    expect(deckDocument("", "a{}</style><script>x</script>")).not.toContain("</style><script>");
  });

  it("is sized from the slides' own boxes, so it needs no script to fit the pane", () => {
    const sizes = slideSizes(deck.html);
    expect(sizes).toEqual([{ w: 1280, h: 720 }]);
    expect(slideTops([...sizes, ...sizes], 524)).toEqual({ tops: [12, 12 + 281.25 + 12], height: Math.ceil(12 + 2 * (281.25 + 12)) });
  });

  it("prints one slide a page at the slides' own size", () => {
    const printed = deckDocument(deck.html, deck.css, { print: true });
    expect(printed).toContain("@page{size:1280px 720px;margin:0}");
    expect(printed).toContain("break-after:page");
    expect(printed.indexOf("Content-Security-Policy")).toBeLessThan(printed.indexOf("<style"));
  });
});
