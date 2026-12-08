// The card under a reply that changed a paper with paper_edit or paper_write: it
// names the paper and the files saved, and links to it on the project's Paper tab.

import { screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Message } from "@/lib/chat/types";
import { PaperChanges, paperChanges } from "./question-cards";
import { renderWithQueries } from "./test-queries";

const paper = { id: "pp1", projectId: "p1", title: "Reef soundscapes", kind: "paper" };
const step = (id: string, tool: string, status: string, path: string, of: object | null = paper) => ({ id, tool, status, summary: `Edited ${path}`, ...(of ? { paper: { ...of, path } } : {}) });
const reply = (activity: object[]): Message => ({ id: "a1", role: "assistant", content: "Done.", status: "completed", activity: activity as never });

describe("PaperChanges", () => {
  it("names the paper and its changed file, with a link to the Paper tab", () => {
    renderWithQueries(<PaperChanges m={reply([step("1", "paper_read", "completed", "paper/main.tex", null), step("2", "paper_edit", "completed", "paper/main.tex"), step("3", "paper_edit", "completed", "paper/main.tex")])} />);
    expect(screen.getByText("Reef soundscapes")).toBeTruthy();
    expect(screen.getByText(/Saved paper\/main\.tex to the project\./)).toBeTruthy();
    expect(screen.getByRole("link", { name: "Open the Paper tab" }).getAttribute("href")).toBe("/projects/p1/paper?paper=pp1");
  });

  it("groups the files by paper and counts many", () => {
    const deck = { id: "pp2", projectId: "p1", title: "Reef talk", kind: "slides" };
    const m = reply([step("1", "paper_write", "completed", "paper/a.tex"), step("2", "paper_write", "completed", "paper/b.tex"), step("3", "paper_edit", "completed", "paper/main.tex"), step("4", "paper_edit", "completed", "slides/slides.md", deck)]);
    expect(paperChanges(m).map((c) => [c.title, c.slides, c.paths.length])).toEqual([
      ["Reef soundscapes", false, 3],
      ["Reef talk", true, 1],
    ]);
    renderWithQueries(<PaperChanges m={m} />);
    expect(screen.getByText(/Saved 3 files to the project\./)).toBeTruthy();
    expect(screen.getByText("Slides")).toBeTruthy();
    expect(screen.getAllByRole("link", { name: "Open the Paper tab" }).map((a) => a.getAttribute("href"))).toEqual(["/projects/p1/paper?paper=pp1", "/projects/p1/paper?paper=pp2"]);
  });

  it("shows nothing for a reply that saved nothing", () => {
    const m = reply([step("1", "paper_edit", "error", "paper/main.tex", null), step("2", "paper_edit", "running", "paper/main.tex"), step("3", "paper_read", "completed", "paper/main.tex"), { id: "4", kind: "paper", status: "asked", title: "Another" }]);
    expect(paperChanges(m)).toEqual([]);
    const { container } = renderWithQueries(<PaperChanges m={m} />);
    expect(container.textContent).toBe("");
  });
});
