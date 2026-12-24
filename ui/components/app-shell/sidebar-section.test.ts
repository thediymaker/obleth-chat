// The Compute item stays active on each of its pages, Folders included.

import { expect, test, vi } from "vitest";
vi.mock("@/lib/session", () => import("@/components/manage/test-utils"));
import { sectionOf } from "./sidebar";

test("Workspaces, Clusters, Devices and Folders are all under Compute", () => {
  for (const path of ["/workspaces", "/clusters", "/devices", "/folders"]) expect(sectionOf(path)).toBe("compute");
  expect(sectionOf("/projects")).toBe("projects");
});
