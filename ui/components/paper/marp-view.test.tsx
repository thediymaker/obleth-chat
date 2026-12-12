import { QueryClientProvider } from "@tanstack/react-query";
import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { renderPage } from "@/components/manage/test-utils";
import { MarpView } from "./marp-view";
import { DECK_POLICY } from "./slides";

const SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"><rect width="4" height="2"/></svg>';

/** A deck that tries what a frame must not do, beside a figure of its own folder. */
const DECK = `---
marp: true
theme: uncover
style: |
  section { background-image: url("https://example.com/tracker.png"); }
---

# Results <script>alert(1)</script>

<img src="x" onerror="alert(1)">

![w:400](figures/plot.svg)

![](https://example.com/remote.png)

![](../paper/outside.png)

---

## ${"A very long slide title about decode throughput on one node ".repeat(3)}
`;

beforeAll(() => {
  // jsdom lays nothing out: the pane is 524 pixels wide here.
  Object.defineProperty(HTMLElement.prototype, "clientWidth", { configurable: true, get: () => 524 });
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver;
});

/** The figure route, as the page reads it. */
const figures = () => vi.spyOn(globalThis, "fetch").mockImplementation(async () => new Response(SVG, { headers: { "content-type": "image/svg+xml" } }));

afterEach(() => vi.restoreAllMocks());

describe("Marp slides in the browser", () => {
  it("draws the deck in a frame without scripts that loads nothing, with the folder's figures handed in", async () => {
    const fetched = figures();
    renderPage(<MarpView projectId="p1" paperId="pa1" folder="slides" deckFolder="slides" text={DECK} mainSha="abc" title="Decode throughput" />);
    const frame = (await screen.findByTestId("marp-frame", {}, { timeout: 10_000 })) as HTMLIFrameElement;
    expect(frame.getAttribute("sandbox")).toBe("");
    expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
    // Two 16:9 slides at the pane's width, with the space around them.
    expect(frame.style.height).toBe(`${Math.ceil(12 + 2 * (500 * (720 / 1280) + 12))}px`);
    await waitFor(() => expect(frame.getAttribute("srcdoc")).toContain(`data:image/svg+xml;base64,${btoa(SVG)}`));
    const doc = frame.getAttribute("srcdoc")!;
    expect(doc).toContain(`<meta http-equiv="Content-Security-Policy" content="${DECK_POLICY}">`);
    const page = new DOMParser().parseFromString(doc, "text/html");
    expect(page.querySelectorAll("script, iframe, link, object, embed")).toHaveLength(0);
    expect([...page.querySelectorAll("*")].flatMap((el) => [...el.attributes].map((a) => a.name)).filter((name) => name.startsWith("on"))).toEqual([]);
    expect([...page.querySelectorAll("img[src]")].map((img) => img.getAttribute("src")!.slice(0, 26))).toEqual(["data:image/svg+xml;base64,"]);
    // The theme's own images are data already, and stay.
    expect(doc).toContain("data:image/svg+xml;utf8,");
    expect(doc).not.toMatch(/example\.com|outside\.png|@import/);
    // Only the folder's figure was asked for, from the figure route.
    expect(fetched.mock.calls.map(([url]) => url)).toEqual(["/api/projects/p1/papers/pa1/figures?path=slides%2Ffigures%2Fplot.svg"]);

    expect(screen.getByText("Slide 1 of 2")).toBeInTheDocument();
    await userEvent.click(screen.getByText(/3 images are left out/));
    const left = screen.getByText(/3 images are left out/).closest("details")!;
    expect(within(left).getByText("https://example.com/remote.png").nextSibling).toHaveTextContent("on the web");
    expect(within(left).getByText("../paper/outside.png").nextSibling).toHaveTextContent("outside the folder");
    // The deck's own CSS named one too.
    expect(within(left).getByText("https://example.com/tracker.png").nextSibling).toHaveTextContent("on the web");
  });

  it("names a PDF of the folder for what it is, and lists the images past the first 60", async () => {
    const fetched = figures();
    const many = Array.from({ length: 62 }, (_, i) => `![](figures/p${i}.png)`).join("\n\n");
    renderPage(<MarpView projectId="p1" paperId="pa1" folder="slides" deckFolder="slides" text={`---\nmarp: true\n---\n\n![](figures/plot.pdf)\n\n${many}\n`} mainSha="abc" title="Decode throughput" />);
    await screen.findByTestId("marp-frame", {}, { timeout: 10_000 });
    await waitFor(() => expect(screen.getByText(/3 images are left out/)).toBeInTheDocument());
    await userEvent.click(screen.getByText(/3 images are left out/));
    const left = screen.getByText(/3 images are left out/).closest("details")!;
    expect(left).toHaveTextContent("slides show PNG, JPEG, GIF, WebP and SVG images from the paper's folder, at most 60");
    expect(within(left).getByText("figures/plot.pdf").nextSibling).toHaveTextContent("a PDF, which a slide cannot show: save it as PNG or SVG");
    expect(within(left).getByText("figures/p60.png").nextSibling).toHaveTextContent("past the 60 images a deck shows");
    expect(within(left).getByText("figures/p61.png").nextSibling).toHaveTextContent("past the 60 images a deck shows");
    // The PDF is never asked for, and only the first 60 files are read.
    const asked = fetched.mock.calls.map(([url]) => String(url));
    expect(asked.some((u) => u.includes("plot.pdf"))).toBe(false);
    expect(asked).toHaveLength(60);
    expect(asked.at(-1)).toContain("p59.png");
  });

  it("prints from a frame of the app's own origin that still runs no scripts", async () => {
    figures();
    renderPage(<MarpView projectId="p1" paperId="pa1" folder="slides" deckFolder="slides" text={DECK} mainSha="abc" title="Decode throughput" />);
    await screen.findByTestId("marp-frame", {}, { timeout: 10_000 });
    await userEvent.click(screen.getByRole("button", { name: "Print or save as PDF" }));
    const print = (await screen.findByTestId("marp-print")) as HTMLIFrameElement;
    expect(print.getAttribute("sandbox")!.split(" ").sort()).toEqual(["allow-modals", "allow-same-origin"]);
    const doc = print.getAttribute("srcdoc")!;
    expect(doc).toContain(`content="${DECK_POLICY}"`);
    expect(doc).toContain("@page{size:1280px 720px;margin:0}");
    expect(doc).not.toMatch(/<script/i);
  });

  it("prints only the deck as the text now reads, once its images are in", async () => {
    let answer: (r: Response) => void = () => {};
    vi.spyOn(globalThis, "fetch").mockImplementation(() => new Promise<Response>((resolve) => (answer = resolve)));
    const props = { projectId: "p1", paperId: "pa1", folder: "slides", deckFolder: "slides", mainSha: "abc", title: "Decode throughput" };
    const view = renderPage(<MarpView {...props} text={"---\nmarp: true\n---\n\n# Old\n\n![](figures/plot.svg)\n"} />);
    await screen.findByTestId("marp-frame", {}, { timeout: 10_000 });
    await userEvent.click(screen.getByRole("button", { name: "Print or save as PDF" }));
    // The figure is still being read.
    expect(await screen.findByText("Getting the slides ready…")).toBeInTheDocument();
    expect(screen.queryByTestId("marp-print")).toBeNull();
    expect(screen.getByRole("button", { name: "Print" })).toBeDisabled();
    answer(new Response(SVG));
    const print = await screen.findByTestId("marp-print");
    expect(print.getAttribute("srcdoc")).toContain("Old");
    // New text not drawn yet: the old deck is not offered.
    view.rerender(
      <QueryClientProvider client={view.client}>
        <MarpView {...props} text={"---\nmarp: true\n---\n\n# New\n\n![](figures/plot.svg)\n"} />
      </QueryClientProvider>,
    );
    expect(screen.queryByTestId("marp-print")).toBeNull();
    await waitFor(() => expect(screen.getByTestId("marp-print").getAttribute("srcdoc")).toContain("New"));
  });

  it("reads a deck's images a few at a time", async () => {
    let now = 0;
    let most = 0;
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => {
      most = Math.max(most, ++now);
      await new Promise((r) => setTimeout(r, 5));
      now--;
      return new Response(SVG);
    });
    const many = Array.from({ length: 12 }, (_, i) => `![](figures/p${i}.svg)`).join("\n\n");
    renderPage(<MarpView projectId="p1" paperId="pa1" folder="slides" deckFolder="slides" text={`---\nmarp: true\n---\n\n${many}\n`} mainSha="abc" title="Decode throughput" />);
    await waitFor(() => expect(globalThis.fetch).toHaveBeenCalledTimes(12), { timeout: 10_000 });
    expect(most).toBeLessThanOrEqual(4);
  });
});
