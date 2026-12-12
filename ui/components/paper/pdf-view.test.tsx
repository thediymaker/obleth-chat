import { act, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const pdf = vi.hoisted(() => {
  const rendered: number[] = [];
  const cancelled: number[] = [];
  const sizes: number[] = [];
  const destroyed = { count: 0 };
  let release: () => void = () => {};
  const page = (n: number) => ({
    getViewport: ({ scale }: { scale: number }) => ({ width: 600 * scale, height: 850 * scale }),
    render: ({ canvas }: { canvas: HTMLCanvasElement }) => {
      sizes.push(canvas.width * canvas.height);
      let fail: (e: Error) => void = () => {};
      const promise = new Promise<void>((resolve, reject) => {
        fail = reject;
        release = () => {
          rendered.push(n);
          resolve();
        };
      });
      return {
        promise,
        cancel: () => {
          cancelled.push(n);
          fail(Object.assign(new Error("cancelled"), { name: "RenderingCancelledException" }));
        },
      };
    },
  });
  const doc = { numPages: 20, getPage: async (n: number) => page(n), loadingTask: { destroy: async () => void destroyed.count++ } };
  return { rendered, cancelled, sizes, destroyed, doc, finish: () => release() };
});

vi.mock("pdfjs-dist/legacy/build/pdf.mjs", () => ({
  GlobalWorkerOptions: { workerPort: {} },
  getDocument: () => ({ promise: Promise.resolve(pdf.doc), destroy: async () => void pdf.destroyed.count++ }),
}));

import { PdfView } from "./pdf-view";

let seen: (pages: number[]) => void;
beforeEach(() => {
  pdf.rendered.length = pdf.cancelled.length = pdf.sizes.length = 0;
  pdf.destroyed.count = 0;
  vi.stubGlobal("fetch", vi.fn(async () => new Response(new Uint8Array([37, 80, 68, 70]))));
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal(
    "IntersectionObserver",
    class {
      targets: Element[] = [];
      constructor(callback: IntersectionObserverCallback) {
        seen = (pages) => callback(this.targets.map((target) => ({ target, isIntersecting: pages.includes(Number((target as HTMLElement).dataset.page)) }) as IntersectionObserverEntry), this as never);
      }
      observe(target: Element) {
        this.targets.push(target);
      }
      disconnect() {}
    },
  );
  vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockReturnValue(624);
  Object.defineProperty(window, "devicePixelRatio", { value: 2, configurable: true });
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

test("draws only the pages in view, within the pixel budget, and stops when closed", async () => {
  const view = render(<PdfView url="/api/paper.pdf" version="1" label="PDF" />);
  await waitFor(() => expect(view.container.querySelectorAll("canvas")).toHaveLength(20));
  // Every page holds its place before any is drawn.
  expect(view.getByLabelText("Page 20")).toHaveStyle({ width: "600px" });
  await act(async () => seen([1, 2]));
  await waitFor(() => expect(pdf.sizes).toHaveLength(2));
  await act(async () => pdf.finish());
  expect(pdf.rendered).toEqual([2]);
  expect(pdf.sizes.every((px) => px <= 8_000_000)).toBe(true);
  // The first page is still drawing when the pane closes: its work is cancelled.
  view.unmount();
  expect(pdf.cancelled).toEqual([1]);
  expect(pdf.sizes).toHaveLength(2);
});

test("a large zoom keeps each page within the pixel budget", async () => {
  const view = render(<PdfView url="/api/paper.pdf" version="1" label="PDF" />);
  await waitFor(() => expect(view.container.querySelectorAll("canvas")).toHaveLength(20));
  for (let i = 0; i < 6; i++) await act(async () => view.getByRole("button", { name: "Zoom in" }).click());
  await waitFor(() => expect(view.getByLabelText("Page 1")).toHaveStyle({ width: "1800px" }));
  await act(async () => seen([1]));
  await waitFor(() => expect(pdf.sizes.length).toBeGreaterThan(0));
  expect(Math.max(...pdf.sizes)).toBeLessThanOrEqual(8_000_000);
});

test("a PDF still loading when the pane closes stops loading", async () => {
  let signal: AbortSignal | undefined;
  vi.stubGlobal(
    "fetch",
    vi.fn((_url: string, init: RequestInit) => {
      signal = init.signal ?? undefined;
      return new Promise<Response>(() => {});
    }),
  );
  const view = render(<PdfView url="/api/paper.pdf" version="1" label="PDF" />);
  await waitFor(() => expect(signal).toBeDefined());
  view.unmount();
  expect(signal!.aborted).toBe(true);
});
