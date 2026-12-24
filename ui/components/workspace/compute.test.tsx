// Compute's tabs follow the features this server has on, in one fixed order.

import { screen, within } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { mockApi, renderPage } from "@/components/manage/test-utils";
import { ComputeTabs } from "./compute";

vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
vi.mock("next/navigation", () => ({ usePathname: () => "/folders", useRouter: () => ({ push: vi.fn() }) }));

test("the tab order is Workspaces, Clusters, Devices, Folders", async () => {
  mockApi(() => ({}), { workspaces: true, clusters: true, devices: true, folders: true });
  renderPage(<ComputeTabs />);
  const tabs = await screen.findByRole("navigation", { name: "Compute" });
  await within(tabs).findByRole("link", { name: "Folders" });
  expect(within(tabs).getAllByRole("link").map((a) => [a.textContent, a.getAttribute("href")])).toEqual([
    ["Workspaces", "/workspaces"],
    ["Clusters", "/clusters"],
    ["Devices", "/devices"],
    ["Folders", "/folders"],
  ]);
});

test("Folders is a tab only while folders are on", async () => {
  mockApi(() => ({}), { workspaces: true, clusters: true, devices: true, folders: false });
  renderPage(<ComputeTabs />);
  const tabs = await screen.findByRole("navigation", { name: "Compute" });
  await within(tabs).findByRole("link", { name: "Devices" });
  expect(within(tabs).queryByRole("link", { name: "Folders" })).toBeNull();
});
