import { expect, test } from "vitest";
import { fileTree, foldersOf } from "./tree";

const files = ["README.md", "src/main.rs", "src/lib/util/mod.rs", "src/lib/util/text.rs", "docs/guide/start.md", "Cargo.toml"].map((path) => ({ path, size: 10 }));

test("files become folders first, then files, each by name", () => {
  const tree = fileTree(files);
  expect(tree.map((n) => n.name)).toEqual(["docs/guide", "src", "Cargo.toml", "README.md"]);
  const src = tree[1]!;
  expect(src.files).toBe(3);
  expect(src.children!.map((n) => n.name)).toEqual(["lib/util", "main.rs"]);
  expect(src.children![0]!.path).toBe("src/lib/util");
  expect(src.children![0]!.children!.map((n) => n.path)).toEqual(["src/lib/util/mod.rs", "src/lib/util/text.rs"]);
  expect(tree[3]!.file?.size).toBe(10);
});

test("a folder that holds only a folder is shown joined with it", () => {
  const tree = fileTree([{ path: "a/b/c/one.txt" }, { path: "a/b/c/two.txt" }]);
  expect(tree).toHaveLength(1);
  expect(tree[0]).toMatchObject({ name: "a/b/c", path: "a/b/c", files: 2 });
});

test("the folders around a file are the ones to open", () => {
  const tree = fileTree(files);
  expect(foldersOf(tree, "src/lib/util/text.rs")).toEqual(["src", "src/lib/util"]);
  expect(foldersOf(tree, "README.md")).toEqual([]);
  expect(foldersOf(tree, "srcx/other")).toEqual([]);
  expect(fileTree([])).toEqual([]);
});
