// Chat's page for a preview's address: it gets a ticket, redeems it and goes back.

import { render, screen, waitFor } from "@testing-library/react";
import { vi } from "vitest";
const apiRequest = vi.hoisted(() => vi.fn());
vi.mock("@/lib/api", async (original) => ({ ...(await original<typeof import("@/lib/api")>()), api: { request: apiRequest } }));
vi.mock("@/components/brand", () => ({ Brand: () => null }));
import { PreviewOpener } from "./preview-opener";

const link = { enter: "https://abc.sbx.example/__obleth/enter", ticket: "t1", url: "https://abc.sbx.example/p?fly=free", origin: "https://abc.sbx.example", running: true };
const replace = vi.fn();
const fetchMock = vi.fn();

beforeEach(() => {
  apiRequest.mockReset();
  replace.mockReset();
  fetchMock.mockReset().mockResolvedValue(new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetchMock);
  Object.defineProperty(window, "location", { configurable: true, value: { ...window.location, replace } });
  sessionStorage.clear();
});

afterEach(() => vi.unstubAllGlobals());

test("it redeems the ticket from Chat's page, then opens the same page of the preview", async () => {
  apiRequest.mockResolvedValue(link);
  render(<PreviewOpener slug="abc" path="/p" query="fly=free" />);
  await waitFor(() => expect(replace).toHaveBeenCalledWith(link.url));
  expect(apiRequest).toHaveBeenCalledWith("/api/previews/abc?path=%2Fp&query=fly%3Dfree", { method: "POST" });
  const [url, init] = fetchMock.mock.calls[0];
  expect(url).toBe(link.enter);
  expect(init).toMatchObject({ method: "POST", mode: "cors", credentials: "include" });
  expect(String(init.body)).toBe("ticket=t1");
});

test("a preview that is not shared says why and opens nothing", async () => {
  apiRequest.mockRejectedValue(new Error("This preview is not shared with you, or it no longer exists."));
  render(<PreviewOpener slug="abc" path={null} query={null} />);
  expect(await screen.findByText(/not shared with you/)).toBeTruthy();
  expect(fetchMock).not.toHaveBeenCalled();
  expect(replace).not.toHaveBeenCalled();
});

test("a browser that keeps coming back stops here instead of looping", async () => {
  const now = Date.now();
  sessionStorage.setItem("obleth-preview-trips:abc", JSON.stringify([now - 3000, now - 2000, now - 1000]));
  render(<PreviewOpener slug="abc" path={null} query={null} />);
  expect(await screen.findByText(/blocking its cookie/)).toBeTruthy();
  expect(apiRequest).not.toHaveBeenCalled();
});

test("a workspace with no app says so at once instead of waiting", async () => {
  apiRequest.mockResolvedValue({ ...link, running: false, idle: true });
  render(<PreviewOpener slug="abc" path={null} query={null} />);
  expect(await screen.findByText(/No app is running/)).toBeTruthy();
  expect(apiRequest).toHaveBeenCalledTimes(1);
  expect(fetchMock).not.toHaveBeenCalled();
});
