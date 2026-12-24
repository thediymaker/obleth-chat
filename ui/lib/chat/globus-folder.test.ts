import { askAbout, crumbs, folderCards, folderUrl, transferItems, type GlobusFolder } from "./globus-folder";
import { needWords, type GlobusNeed } from "./transfer-card";

const folder = (id: string, path: string): GlobusFolder => ({ collection: { id, name: `Collection ${id}` }, path, entries: [{ name: "a.log", type: "file", size: 5, modified: "" }], offset: 0, more: 0 });
const step = (card: unknown, status = "completed") => ({ status, card });

test("a reply shows the last folder it listed on each collection", () => {
  const cards = folderCards([step({ kind: "globus-folder", folder: folder("1", "/") }), step({ kind: "globus-folder", folder: folder("2", "/x/") }), step({ kind: "globus-folder", folder: folder("1", "/ada/") }), step({ kind: "globus-folder", folder: folder("3", "/") }, "error"), step({ kind: "globus-folder" }), {}]);
  expect(cards.map((c) => [c.collection.id, c.path])).toEqual([["2", "/x/"], ["1", "/ada/"]]);
  expect(folderCards(undefined)).toEqual([]);
});

test("paths lead back to the root and folders keep their names when they move", () => {
  expect(crumbs("/data/run 7/").map((c) => c.path)).toEqual(["/", "/data/", "/data/run 7/"]);
  expect(crumbs("/")).toHaveLength(1);
  expect(transferItems("/data/", [{ name: "run-7", type: "dir", size: 0, modified: "" }, { name: "n.txt", type: "file", size: 1, modified: "" }], "/~/in/")).toEqual([
    { source_path: "/data/run-7/", destination_path: "/~/in/run-7/", recursive: true },
    { source_path: "/data/n.txt", destination_path: "/~/in/n.txt", recursive: false },
  ]);
  expect(folderUrl("c", "/a b/&c/", true, 200)).toBe("/api/globus/collections/c/folder?path=%2Fa+b%2F%26c%2F&hidden=true&offset=200");
});

test("asking about files names them before what was typed", () => {
  const f = folder("1", "/ada/");
  expect(askAbout(f, f.entries, " why did it fail? ")).toBe("On Collection 1 (Globus), `/ada/a.log`: why did it fail?");
  expect(askAbout(f, Array.from({ length: 12 }, (_, i) => ({ ...f.entries[0], name: `${i}` })), "")).toContain("and 2 more");
});

test("a missing consent reads as consent, even when Globus sends it as a sign-in", () => {
  const need = (more: Partial<GlobusNeed>): GlobusNeed => ({ key: "k", reason: "authorization", scopes: [], parameters: {}, message: "", collections: [{ id: "c", name: "Campus storage" }], ...more });
  expect(needWords(need({ scopes: ["urn:x[*https://auth.globus.org/scopes/c/data_access]"], parameters: { prompt: "login" } })).title).toBe("Allow Chat to reach Campus storage");
  expect(needWords(need({ scopes: ["https://auth.globus.org/scopes/c/https"], reason: "consent" })).title).toBe("Allow Chat to open files on Campus storage");
  expect(needWords(need({ parameters: { session_required_identities: ["i"] } })).title).toBe("Sign in to Globus again");
  expect(needWords(need({ reason: "reconnect" }), "Then open the folder again.").text).toMatch(/Then open the folder again\.$/);
});
