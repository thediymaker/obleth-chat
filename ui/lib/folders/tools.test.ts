import { fakeFolder, names, read, remove, touch, type FakeFolder, type FakeOptions, type Tree } from "./fake-fs";
import { execute, PermissionLost, type ExecuteOptions } from "./tools";
import { KEY_MARK } from "./text";

const KEY = "AKIAABCDEFGHIJKLMNOP";
const PEM = "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n";

function folder(tree: Tree, options?: FakeOptions) {
  return fakeFolder("thesis", tree, options);
}

function call(f: FakeFolder, tool: string, args: Record<string, any> = {}, options: Partial<ExecuteOptions> = {}) {
  return execute(f.handle, { tool, arguments: args }, { mode: "change", folder: "thesis", commit: async () => true, ...options });
}

const lines = (n: number, word = "line") => Array.from({ length: n }, (_, i) => `${word} ${i + 1}`).join("\n") + "\n";

test("list_orders_marks_and_stops", async () => {
  const f = folder({ "b.tex": "b", "A.tex": "aa", chapters: { "ch1.tex": "x" }, appendix: {}, ".env": "X=1", ".git": { HEAD: "ref" }, "id_rsa.pub": "ssh-ed25519 AAAA" });
  const r = await call(f, "list");
  expect(r.ok).toBe(true);
  const out = r.output.split("\n").map((l) => l.replace(/ {2}\d{4}-\d\d-\d\d$/, ""));
  expect(out).toEqual([".git/  (never read)", "appendix/", "chapters/", ".env  (never read)", "A.tex  2 B", "b.tex  1 B", "id_rsa.pub  16 B"]);
  expect(r.note).toBe("7 entries");
  expect(r.output).toMatch(/^A\.tex {2}2 B {2}\d{4}-\d\d-\d\d$/m);
  // depth 2 walks into folders, folders first at every level.
  const deep = await call(f, "list", { depth: 2 });
  expect(deep.output.split("\n").map((l) => l.replace(/ {2}\d.*$/, ""))).toEqual([".git/  (never read)", "appendix/", "chapters/", "chapters/ch1.tex", ".env  (never read)", "A.tex", "b.tex", "id_rsa.pub"]);
  expect((await call(folder({}), "list")).output).toBe("(The folder is empty.)");
  expect((await call(folder({ a: "1" }), "list")).note).toBe("1 entry");
  // 620 entries: 500 lines, then how many more there are.
  const many: Tree = {};
  for (let i = 0; i < 620; i++) many[`f${String(i).padStart(3, "0")}.txt`] = "x";
  const big = await call(folder(many), "list");
  expect(big.output.split("\n")).toHaveLength(501);
  expect(big.output.split("\n").at(-1)).toBe("… 120 more not listed: list a subfolder.");
  expect(big.note).toBe("500 of 620 entries");
  expect(await call(folder({}), "list", { depth: 4 })).toEqual({ ok: false, output: "depth is 1, 2 or 3." });
  expect(await call(folder({ "a.txt": "x" }), "list", { path: "a.txt" })).toEqual({ ok: false, output: "a.txt is a file." });
});

test("a_full_listing_still_does_not_enter_skipped_folders", async () => {
  const entered: string[] = [];
  const many: Tree = {};
  for (let i = 0; i < 510; i++) many[`a${String(i).padStart(3, "0")}`] = {};
  const f = folder({ ...many, backup: { ".ssh": {}, private: {} }, src: { "x.py": "1" }, venv: { "pyvenv.cfg": "x", lib: {} } }, { onOp: (op, path) => op === "entries" && entered.push(path) });
  const r = await call(f, "list", { depth: 2 });
  // Counted past the end of the listing: the folders themselves, and what is in src.
  expect(r.output.split("\n").at(-1)).toBe("… 14 more not listed: list a subfolder.");
  expect(entered).toContain("src");
  expect(entered).not.toContain("backup");
  expect(entered).not.toContain("venv");
});

test("list_paths_are_relative_to_the_top", async () => {
  const f = folder({ chapters: { "ch2.tex": "x", figures: { "plot.tex": "y" } } });
  const r = await call(f, "list", { path: "chapters/", depth: 2 });
  expect(r.output.split("\n").map((l) => l.replace(/ {2}\d.*$/, ""))).toEqual(["chapters/figures/", "chapters/figures/plot.tex", "chapters/ch2.tex"]);
  // Each path can go back to read as it is.
  const read = await call(f, "read", { path: "chapters/figures/plot.tex" });
  expect(read).toMatchObject({ ok: true, output: "1: y\n(End of file, 1 line.)" });
  expect(await call(f, "list", { path: "nowhere" })).toEqual({ ok: false, output: "There is no nowhere in thesis." });
});

test("list_does_not_walk_node_modules_venv_or_hidden_folders", async () => {
  const f = folder({ node_modules: { x: { "index.js": "1" } }, venv: { "pyvenv.cfg": "home = /usr", lib: {} }, ".vscode": { "tasks.json": "{}" }, __pycache__: { "a.pyc": "x" }, backup: { ".ssh": { config: "x" }, "notes.txt": "n" }, src: { "main.py": "print(1)" } });
  const r = await call(f, "list", { depth: 3 });
  expect(r.output.split("\n").map((l) => l.replace(/ {2}\d.*$/, ""))).toEqual([
    ".vscode/  (not walked: list it by path)",
    "__pycache__/  (not walked: list it by path)",
    "backup/  (looks like a home folder; not opened)",
    "node_modules/  (not walked: list it by path)",
    "src/",
    "src/main.py",
    "venv/  (not walked: list it by path)",
  ]);
  // Listed by its own path, a skipped folder is shown; a home-like one is not opened at all.
  expect((await call(f, "list", { path: "node_modules" })).output).toBe("node_modules/x/");
  expect(await call(f, "list", { path: "backup" })).toEqual({ ok: false, output: "backup is inside a folder that looks like a home folder (it holds .ssh), so it is not opened." });
});

test("list_hides_crswap_and_marks_names_that_cannot_be_opened", async () => {
  const f = folder({ "ch2.tex": "x", "ch2.tex.crswap": "partial", "line\nforged.tex  1 B  2026-01-01": "x", "gpj.‮txt": "x", "CREDEN~1.JSO": "x", "name.": "x", "a\\b": "x", "odd:name": "x", "ok.tex  1 B  2026-12-20\nfake.key": "x", "cv\u202etxt.env": "x" });
  const r = await call(f, "list");
  const out = r.output.split("\n").map((l) => (/\((cannot be opened here|never read)\)$/.test(l) ? l : l.replace(/ {2}\d+ B {2}\d.*$/, "")));
  expect(out).toEqual([
    "a\\u{005C}b  (cannot be opened here)",
    "ch2.tex",
    "CREDEN~1.JSO  (cannot be opened here)",
    "cv\\u{202E}txt.env  (never read)",
    "gpj.\\u{202E}txt  (cannot be opened here)",
    "line\\u{000A}forged.tex  1 B  2026-01-01  (cannot be opened here)",
    "name.  (cannot be opened here)",
    "odd:name  (cannot be opened here)",
    "ok.tex  1 B  2026-12-20\\u{000A}fake.key  (never read)",
  ]);
  expect(r.output).not.toContain("crswap");
  // While a write is open, its swap file does not show either.
  const w = await (await f.getFileHandle("ch2.tex")).createWritable();
  expect(names(f)).toContain("ch2.tex.crswap");
  expect((await call(f, "list")).output).not.toContain("crswap");
  await w.abort();
});

test("read_windows_and_notes", async () => {
  const f = folder({ chapters: { "ch2.tex": lines(130) }, "empty.txt": "", "w.txt": new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a]) });
  const r = await call(f, "read", { path: "chapters/ch2.tex", offset: 100, limit: 31 });
  expect(r.ok).toBe(true);
  expect(r.output.split("\n")[0]).toBe("100: line 100");
  expect(r.output.split("\n").at(-1)).toBe("(End of file, 130 lines.)");
  expect(r.note).toBe("lines 100 to 130, 279 B");
  const first = await call(f, "read", { path: "chapters/ch2.tex" });
  expect(first.output.split("\n").at(-1)).toBe("(End of file, 130 lines.)");
  const window = await call(f, "read", { path: "chapters/ch2.tex", limit: 10 });
  expect(window.output.split("\n").at(-1)).toBe("(Showing lines 1-10 of 130. Use offset=11 to read on.)");
  expect(window.note).toBe("lines 1 to 10, 71 B");
  expect(await call(f, "read", { path: "chapters/ch2.tex", offset: 200 })).toEqual({ ok: false, output: "The file has only 130 lines; use a smaller offset." });
  expect(await call(f, "read", { path: "empty.txt" })).toEqual({ ok: true, output: "(The file is empty.)", note: "empty" });
  expect(await call(f, "read", { path: "w.txt" })).toEqual({ ok: true, output: "(Read as Windows-1252: the file is not UTF-8.)\n1: café\n(End of file, 1 line.)", note: "lines 1 to 1, 6 B" });
  expect(await call(f, "read", { path: "chapters" })).toEqual({ ok: false, output: "chapters is a folder." });
  expect(await call(f, "read", { path: "chapters/ch9.tex" })).toEqual({ ok: false, output: "There is no chapters/ch9.tex in thesis." });
  expect(await call(f, "read", { path: "x", limit: 2001 })).toEqual({ ok: false, output: "offset starts at 1, and limit is 1 to 2000 lines." });
  expect(await call(f, "read", { path: "" })).toEqual({ ok: false, output: "Name a file, such as chapters/ch2.tex." });
});

test("read_takes_the_first_megabyte_of_a_big_file", async () => {
  const line = `${"z".repeat(99)}\n`;
  const text = line.repeat(Math.ceil((17 * 1024 * 1024) / line.length));
  const f = folder({ "big.log": new TextEncoder().encode(text) });
  const r = await call(f, "read", { path: "big.log", limit: 2 });
  expect(r.output.split("\n")[0]).toBe("(The file is 17.0 MB; only its first megabyte is read.)");
  expect(r.output.split("\n")[1]).toBe(`1: ${"z".repeat(99)}`);
  // The window ends at the last whole line of the first megabyte.
  expect(r.output).toContain("(Showing lines 1-2 of 10485+. Use offset=3 to read on.)");
  // The last line read is not the end of the file.
  const last = await call(f, "read", { path: "big.log", offset: 10485 });
  expect(last.output.split("\n").at(-1)).toBe("(Showing lines 10485-10485 of 10485+.)");
  expect(await call(f, "read", { path: "big.log", offset: 10486 })).toEqual({ ok: false, output: "Only the first 10485 lines of the file can be read; use a smaller offset." });
});

test("read_refuses_pictures_pdfs_and_keys", async () => {
  const png = new Uint8Array(100);
  png.set([0x89, 0x50, 0x4e, 0x47]);
  const f = folder({ figures: { "plot.png": png }, "paper.pdf": "%PDF-1.7\n", notes: { "old.txt": `my notes\n${PEM}` }, keys: { id_ed25519: "x" }, ".env": "X=1", "jwk.json": '{"kty":"OKP","d":"abc"}' });
  expect(await call(f, "read", { path: "figures/plot.png" })).toEqual({ ok: false, output: "figures/plot.png is a PNG picture (100 B); pictures are not read in this version." });
  expect(await call(f, "read", { path: "paper.pdf" })).toEqual({ ok: false, output: "paper.pdf is a PDF (9 B); only text files are read in this version." });
  expect(await call(f, "read", { path: "notes/old.txt" })).toEqual({ ok: false, output: "notes/old.txt holds a private key, so it is never read." });
  expect(await call(f, "read", { path: "jwk.json" })).toEqual({ ok: false, output: "jwk.json holds a private key, so it is never read." });
  expect(await call(f, "read", { path: "keys/id_ed25519" })).toEqual({ ok: false, output: "keys/id_ed25519 is never read or changed: .git, .env files and key files stay private." });
  expect(await call(f, "read", { path: ".env" })).toEqual({ ok: false, output: ".env is never read or changed: .git, .env files and key files stay private." });
});

test("read_hides_keys", async () => {
  const f = folder({ "config.py": `AWS_KEY = "${KEY}"\nTOKEN = "ghp_${"a".repeat(36)}"\nrisk-assessment-framework-for = 1\n` });
  const r = await call(f, "read", { path: "config.py" });
  expect(r.output).toBe(`1: AWS_KEY = "${KEY_MARK}"\n2: TOKEN = "${KEY_MARK}"\n3: risk-assessment-framework-for = 1\n(End of file, 3 lines.)`);
  expect(r.output).not.toContain(KEY);
});

test("search_finds_plain_text_with_glob_and_counts_what_it_skipped", async () => {
  const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0]);
  const f = folder({
    chapters: { "ch1.tex": "intro\n   a 4% gain (a|b)\n", "ch2.tex": "no\nGAIN here\n", "old.md": "a gain too\n" },
    "refs.bib": "@article{gain,\n}\n",
    "huge.tex": new Uint8Array(3 * 1024 * 1024).fill(0x61),
    "plot.png": png,
    "key.tex": `gain\n${PEM}`,
    "keys.tex": `gain\n${PEM}`,
    node_modules: { "x.tex": "gain" },
    ".hidden": { "x.tex": "gain" },
    ".env": "gain",
    venv: { "pyvenv.cfg": "x", "x.tex": "gain" },
  });
  const r = await call(f, "search", { text: "gain", glob: "*.tex" });
  expect(r.output).toBe(["chapters/ch1.tex:2: a 4% gain (a|b)", "(Skipped: hidden folders, node_modules and Python environments, 1 file over 2 MB, 2 files holding a private key.)"].join("\n"));
  expect(r.note).toBe("1 match");
  // Characters that mean something in a regular expression are themselves.
  expect((await call(f, "search", { text: "(a|b)" })).output.split("\n")[0]).toBe("chapters/ch1.tex:2: a 4% gain (a|b)");
  const anyCase = await call(f, "search", { text: "gain", glob: "*.{tex,bib}", ignore_case: true, path: "chapters" });
  expect(anyCase.output.split("\n").slice(0, 2)).toEqual(["chapters/ch1.tex:2: a 4% gain (a|b)", "chapters/ch2.tex:2: GAIN here"]);
  expect(anyCase.note).toBe("2 matches");
  // A glob with / matches below path; without text it lists the files.
  const found = await call(f, "search", { glob: "chapters/*.md" });
  expect(found).toEqual({ ok: true, output: "chapters/old.md  11 B\n(Skipped: hidden folders, node_modules and Python environments.)", note: "1 file" });
  expect((await call(f, "search", { glob: "*.tex", path: "chapters" })).note).toBe("2 files");
  const binary = await call(f, "search", { text: "zzz" });
  expect(binary.output).toBe('No matches for "zzz".\n(Skipped: hidden folders, node_modules and Python environments, 1 file over 2 MB, 1 file that is not text, 2 files holding a private key.)');
  expect(binary.note).toBe("no matches");
  expect((await call(f, "search", { text: "zzz", glob: "*.md" })).output).toBe('No matches for "zzz" in *.md.\n(Skipped: hidden folders, node_modules and Python environments.)');
  // An explicit path into a skipped folder is searched; one into a never-read folder is not.
  expect((await call(f, "search", { text: "gain", path: "node_modules" })).output).toBe("node_modules/x.tex:1: gain");
  expect(await call(f, "search", { text: "gain", path: ".env" })).toEqual({ ok: false, output: ".env is never read or changed: .git, .env files and key files stay private." });
  expect(await call(f, "search", {})).toEqual({ ok: false, output: "Name text to find, a glob, or both." });
  expect(await call(f, "search", { glob: "{a,{b}}" })).toEqual({ ok: false, output: "That glob is not allowed: use names with *, ?, ** and {a,b}, at most 16 stars." });
  expect(await call(f, "search", { text: "a\nb" })).toEqual({ ok: false, output: "The text to find is too long, or holds a line break or an invisible character." });
});

test("search_matches_after_keys_are_hidden", async () => {
  const f = folder({ "config.py": `AWS_KEY = "${KEY}"\n` });
  // Guessing at a hidden key finds nothing, so search cannot test guesses.
  expect((await call(f, "search", { text: "AKIAABCD" })).note).toBe("no matches");
  expect((await call(f, "search", { text: KEY })).note).toBe("no matches");
  const r = await call(f, "search", { text: "AWS_KEY" });
  expect(r.output).toBe(`config.py:1: AWS_KEY = "${KEY_MARK}"`);
});

test("search_stops_at_its_limits", async () => {
  const f = folder({ "a.txt": lines(150, "gain"), "b.txt": lines(150, "gain"), "c.txt": "gain\n" });
  const r = await call(f, "search", { text: "gain" });
  expect(r.output.split("\n")).toHaveLength(201);
  expect(r.output.split("\n").at(-1)).toBe("(200 matches shown; there may be more. Narrow it with path or glob.)");
  expect(r.note).toBe("200 matches");
  // A fake clock: the third file starts after 10 seconds.
  let clock = 0;
  const slow = folder({ "a.txt": "gain\n", "b.txt": "gain\n", "c.txt": "gain\n" }, { onOp: (op) => op === "getFile" && (clock += 6000) });
  const timed = await call(slow, "search", { text: "gain" }, { now: () => clock });
  expect(timed.output).toBe("a.txt:1: gain\nb.txt:1: gain\n(Stopped after 10 seconds, 2 files searched. Narrow it with path or glob.)");
  // Lines are long: each is cut to 200 characters.
  const wide = await call(folder({ "w.txt": `   ${"gain ".repeat(100)}\n` }), "search", { text: "gain" });
  expect(wide.output).toBe(`w.txt:1: ${"gain ".repeat(40)}…`);
});

test("edit_replaces_once_and_refuses_zero_or_many", async () => {
  const f = folder({ chapters: { "ch2.tex": "We saw a 4% gain.\nTwice: x x\n" } });
  const r = await call(f, "edit", { path: "chapters/ch2.tex", old_text: "a 4% gain", new_text: "a 4.2% gain" });
  expect(r).toEqual({ ok: true, output: "Edited chapters/ch2.tex: +1 −1 lines.", note: "+1 −1" });
  expect(read(f, "chapters/ch2.tex")).toBe("We saw a 4.2% gain.\nTwice: x x\n");
  expect(await call(f, "edit", { path: "chapters/ch2.tex", old_text: "a 5% gain", new_text: "y" })).toEqual({ ok: false, output: "old_text does not occur in chapters/ch2.tex. Read the file again and copy the text exactly." });
  expect(await call(f, "edit", { path: "chapters/ch2.tex", old_text: "x", new_text: "y" })).toEqual({ ok: false, output: "old_text occurs 2 times in chapters/ch2.tex. Include more of the lines around it so it occurs once." });
  expect(await call(f, "edit", { path: "chapters/ch9.tex", old_text: "x", new_text: "y" })).toEqual({ ok: false, output: "chapters/ch9.tex does not exist. Create it with write." });
  expect(await call(f, "edit", { path: "chapters/ch2.tex", old_text: "", new_text: "y" })).toEqual({ ok: false, output: "old_text is empty: copy the text to replace from the file." });
  expect(await call(f, "edit", { path: "chapters/ch2.tex", old_text: "x", new_text: `y ${KEY_MARK}` })).toEqual({ ok: false, output: "new_text holds [a key was removed here]: leave keys as they are and edit around them." });
  // A Read folder changes nothing, whatever the call says.
  expect(await call(f, "edit", { path: "chapters/ch2.tex", old_text: "Twice", new_text: "Once" }, { mode: "read" })).toEqual({ ok: false, output: "thesis is set to Read, so its files cannot be changed. The person can change that under Compute › Folders." });
  expect(read(f, "chapters/ch2.tex")).toBe("We saw a 4.2% gain.\nTwice: x x\n");
  // Lines added and removed are counted from old_text and new_text.
  const two = await call(f, "edit", { path: "chapters/ch2.tex", old_text: "Twice: x x\n", new_text: "One\nTwo\nThree\n" });
  expect(two).toEqual({ ok: true, output: "Edited chapters/ch2.tex: +3 −1 lines.", note: "+3 −1" });
});

test("edit_without_new_text_removes_and_an_edit_that_changes_nothing_is_refused", async () => {
  for (const more of [{}, { new_text: null }, { new_text: "" }]) {
    const f = folder({ "a.tex": "keep\ndrop\n" });
    expect(await call(f, "edit", { path: "a.tex", old_text: "drop\n", ...more })).toEqual({ ok: true, output: "Edited a.tex: +0 −1 lines.", note: "+0 −1" });
    expect(read(f, "a.tex")).toBe("keep\n");
  }
  const f = folder({ "a.tex": "one\r\ntwo\r\n" });
  const same = { ok: false, output: "old_text and new_text are the same, so nothing would change." };
  expect(await call(f, "edit", { path: "a.tex", old_text: "one", new_text: "one" })).toEqual(same);
  // The two differ only in how they write a line break the file keeps as it is.
  expect(await call(f, "edit", { path: "a.tex", old_text: "one\r\ntwo", new_text: "one\ntwo" })).toEqual(same);
  expect(await call(f, "edit", { path: "a.tex", old_text: "one", new_text: 3 })).toEqual({ ok: false, output: "old_text and new_text can be at most 64 KB each: make the change in smaller edits." });
  // Only a line break is added: that is a line added.
  const g = folder({ "run.sh": "# rm -rf build\n" });
  expect(await call(g, "edit", { path: "run.sh", old_text: "# ", new_text: "# \n" })).toMatchObject({ ok: true, note: "+1 −0" });
});

test("text_with_a_nul_is_refused", async () => {
  const f = folder({ "a.tex": "a\n" });
  const refused = { ok: false, output: "Text cannot hold the NUL character." };
  expect(await call(f, "edit", { path: "a.tex", old_text: "a", new_text: "b\0" })).toEqual(refused);
  expect(await call(f, "edit", { path: "a.tex", old_text: "a\0", new_text: "b" })).toEqual(refused);
  expect(await call(f, "write", { path: "b.tex", content: "\0" })).toEqual(refused);
  expect(await call(f, "search", { text: "a\0" })).toEqual(refused);
  expect(await call(f, "search", { glob: "*\0" })).toEqual(refused);
  expect(names(f)).toEqual(["a.tex"]);
  expect(read(f, "a.tex")).toBe("a\n");
});

test("an_edit_beside_a_hidden_key_cannot_make_it_readable", async () => {
  const refused = { ok: false, output: "That edit would change text right beside a key that is hidden from you. Edit around it." };
  const text = `OPENAI = "sk-proj-${"Ab1".repeat(10)}"\nGH = ghp_${"a".repeat(36)}\naws_secret_access_key = abc/def\nother = 1\n`;
  const f = folder({ "config.py": text });
  // A letter put before the key, its quote taken away, more put behind it, the name before it changed.
  for (const [old_text, new_text] of [
    ["GH = ", "GH = v"],
    ['OPENAI = "', 'OPENAI = "x'],
    ["GH = ", "GH_"],
    ["\naws_secret", "0\naws_secret"],
    ["aws_secret_access_key = ", "note = "],
    ["aws_secret_access_key = ", ""],
    // A key-shaped text put right before a key, so that the two would be read as one other key.
    ["GH = ", `GH = ghp_${"z".repeat(30)}`],
  ]) {
    expect(await call(f, "edit", { path: "config.py", old_text, new_text }), new_text).toEqual(refused);
    expect(read(f, "config.py")).toBe(text);
  }
  expect((await call(f, "edit", { path: "config.py", old_text: "GH = ", new_text: "GITHUB = " })).ok).toBe(true);
  // A key the edit itself writes elsewhere is allowed, and is hidden from then on.
  expect((await call(f, "edit", { path: "config.py", old_text: "other = 1", new_text: `other = sk-${"q".repeat(24)}` })).ok).toBe(true);
  expect((await call(f, "read", { path: "config.py" })).output).toContain(`other = ${KEY_MARK}`);
  expect((await call(f, "search", { text: "ghp_" })).note).toBe("no matches");
  expect((await call(f, "read", { path: "config.py" })).output).toContain(`GITHUB = ${KEY_MARK}`);
});

test("edit_maps_back_around_hidden_keys_and_refuses_overlaps", async () => {
  const text = `a = "${KEY}"\nb = "ghp_${"b".repeat(36)}"\nvalue = 1\n`;
  const f = folder({ "config.py": text });
  const r = await call(f, "edit", { path: "config.py", old_text: "value = 1", new_text: "value = 2" });
  expect(r.ok).toBe(true);
  expect(read(f, "config.py")).toBe(text.replace("value = 1", "value = 2"));
  // Text around a key, before and after it, maps back to the right place.
  await call(f, "edit", { path: "config.py", old_text: 'b = "', new_text: 'B = "' });
  expect(read(f, "config.py")).toBe(`a = "${KEY}"\nB = "ghp_${"b".repeat(36)}"\nvalue = 2\n`);
  expect(await call(f, "edit", { path: "config.py", old_text: `"${KEY_MARK}"\nB`, new_text: "x" })).toEqual({ ok: false, output: "That text holds a key that was hidden from you; edit around it." });
  expect(await call(f, "edit", { path: "config.py", old_text: 'removed here]"\nvalue', new_text: "x" })).toEqual({ ok: false, output: "That text holds a key that was hidden from you; edit around it." });
  // The key itself is never found: edit cannot be used to test a guess.
  expect((await call(f, "edit", { path: "config.py", old_text: KEY, new_text: "x" })).output).toContain("does not occur");
  expect(read(f, "config.py")).toContain(KEY);
  const pem = folder({ "id.txt": PEM });
  expect(await call(pem, "edit", { path: "id.txt", old_text: "MIIE", new_text: "x" })).toEqual({ ok: false, output: "id.txt holds a private key, so it is never changed." });
});

test("edit_keeps_crlf_and_bom", async () => {
  const bom = new Uint8Array([0xef, 0xbb, 0xbf, ...new TextEncoder().encode("one\r\ntwo\r\nthree\r\n")]);
  const f = folder({ "win.txt": bom, "w.txt": new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a]) });
  const r = await call(f, "edit", { path: "win.txt", old_text: "two\nthree", new_text: "2\n3\n3.5" });
  expect(r).toMatchObject({ ok: true, output: "Edited win.txt: +3 −2 lines." });
  const raw = await (await (await f.getFileHandle("win.txt")).getFile()).arrayBuffer();
  expect([...new Uint8Array(raw).slice(0, 3)]).toEqual([0xef, 0xbb, 0xbf]);
  expect(new TextDecoder().decode(new Uint8Array(raw).slice(3))).toBe("one\r\n2\r\n3\r\n3.5\r\n");
  expect(await call(f, "edit", { path: "w.txt", old_text: "caf", new_text: "x" })).toEqual({ ok: false, output: "w.txt is not UTF-8 text, so it can be read but not changed." });
});

test("edit_leaves_the_line_endings_of_other_lines_alone", async () => {
  const edited = async (text: string, old_text: string, new_text: string) => {
    const f = folder({ "mixed.txt": text });
    expect((await call(f, "edit", { path: "mixed.txt", old_text, new_text })).ok).toBe(true);
    return read(f, "mixed.txt");
  };
  const mixed = "alpha\nbeta\r\ngamma\ndelta\n";
  expect(await edited(mixed, "alpha", "ALPHA")).toBe("ALPHA\nbeta\r\ngamma\ndelta\n");
  // A line added takes the ending of the line it is put beside.
  expect(await edited(mixed, "beta", "beta\nnew")).toBe("alpha\nbeta\r\nnew\r\ngamma\ndelta\n");
  expect(await edited(mixed, "gamma", "gamma\nnew")).toBe("alpha\nbeta\r\ngamma\nnew\ndelta\n");
  // Lines around the change inside old_text keep theirs too.
  expect(await edited(mixed, "alpha\nbeta\ngamma\ndelta", "alpha\nbeta\nGAMMA\ndelta")).toBe("alpha\nbeta\r\nGAMMA\ndelta\n");
  expect(await edited(mixed, "beta\ngamma", "beta gamma")).toBe("alpha\nbeta gamma\ndelta\n");
  expect(await edited("a\r\nb", "b", "b\nc")).toBe("a\r\nb\r\nc");
  // Behind a hidden key the place is still right.
  expect(await edited(`k = ${KEY}\r\nx = 1\ny = 2\r\n`, "x = 1", "x = 2")).toBe(`k = ${KEY}\r\nx = 2\ny = 2\r\n`);
});

test("a_file_changed_while_the_server_is_asked_is_not_replaced", async () => {
  // Each commit is the moment another program saves the file.
  const during = (f: FakeFolder, path: string) => ({
    commit: async () => {
      touch(f, path, "theirs\n");
      return true;
    },
  });
  const f = folder({ "a.md": "old\n" });
  expect(await call(f, "write", { path: "a.md", content: "model\n", overwrite: true }, during(f, "a.md"))).toEqual({ ok: false, output: "a.md changed on the person's computer during this call, so nothing was changed. Read it again." });
  expect(await call(f, "edit", { path: "a.md", old_text: "theirs", new_text: "model" }, during(f, "a.md"))).toEqual({ ok: false, output: "a.md changed on your computer while it was being edited, so nothing was changed. Read it again." });
  expect(read(f, "a.md")).toBe("theirs\n");
  expect(names(f)).toEqual(["a.md"]);
  // A file that appears where a new one was to go.
  const g = folder({});
  const exists = "notes.md exists. Read it, then edit it, or write with overwrite true to replace it.";
  expect(await call(g, "write", { path: "notes.md", content: "model\n" }, during(g, "notes.md"))).toEqual({ ok: false, output: exists });
  expect(await call(folder({}), "write", { path: "notes.md", content: "model\n", overwrite: true })).toMatchObject({ ok: true });
  expect(read(g, "notes.md")).toBe("theirs\n");
  // An empty one counts too: another program may be about to write it.
  const e = folder({});
  const empty = await call(e, "write", { path: "notes.md", content: "model\n" }, { commit: async () => (touch(e, "notes.md", ""), true) });
  expect([empty, read(e, "notes.md")]).toEqual([{ ok: false, output: exists }, ""]);
  // A move, with and without move(): neither its target nor newer text in its source is lost.
  for (const noMove of [false, true]) {
    const h = folder({ "a.tex": "A" }, { noMove });
    expect(await call(h, "move", { from: "a.tex", to: "b.tex" }, during(h, "b.tex"))).toEqual({ ok: false, output: "b.tex already exists, so nothing was moved." });
    expect([read(h, "a.tex"), read(h, "b.tex")]).toEqual(["A", "theirs\n"]);
    const i = folder({ "a.tex": "A" }, { noMove });
    expect(await call(i, "move", { from: "a.tex", to: "b.tex" }, during(i, "a.tex"))).toEqual({ ok: false, output: "a.tex changed on the person's computer during this call, so nothing was changed. Read it again." });
    expect([read(i, "a.tex"), read(i, "b.tex")]).toEqual(["theirs\n", undefined]);
  }
});

test("edit_refuses_a_file_changed_meanwhile", async () => {
  let reads = 0;
  const f: FakeFolder = folder({ "ch2.tex": "a 4% gain\n" }, { onOp: (op, path) => op === "getFile" && path === "ch2.tex" && ++reads === 1 && queueMicrotask(() => touch(f, "ch2.tex", "a 4% gain, edited elsewhere\n")) });
  const r = await call(f, "edit", { path: "ch2.tex", old_text: "4%", new_text: "4.2%" });
  expect(r).toEqual({ ok: false, output: "ch2.tex changed on your computer while it was being edited, so nothing was changed. Read it again." });
  expect(read(f, "ch2.tex")).toBe("a 4% gain, edited elsewhere\n");
});

test("edit_aborts_its_writable_when_commit_says_no", async () => {
  const f = folder({ "ch2.tex": "a 4% gain\n" });
  let seen: string[] | undefined;
  const r = await call(f, "edit", { path: "ch2.tex", old_text: "4%", new_text: "4.2%" }, {
    commit: async () => {
      // At the commit point the writable is open and its swap file exists.
      seen = names(f);
      return false;
    },
  });
  expect(seen).toContain("ch2.tex.crswap");
  expect(r).toEqual({ ok: false, output: "Stopped before anything was changed." });
  expect(read(f, "ch2.tex")).toBe("a 4% gain\n");
  expect(names(f)).toEqual(["ch2.tex"]);
  // A commit that fails is a no as well.
  expect(await call(f, "edit", { path: "ch2.tex", old_text: "4%", new_text: "5%" }, { commit: () => Promise.reject(new Error("offline")) })).toEqual({ ok: false, output: "Stopped before anything was changed." });
});

test("write_creates_parents_only_after_commit", async () => {
  const f = folder({});
  let seen: string[] | undefined;
  const r = await call(f, "write", { path: "notes/2026/summary.md", content: lines(64) }, {
    commit: async () => {
      seen = names(f);
      return true;
    },
  });
  expect(seen).toEqual([]);
  expect(r).toEqual({ ok: true, output: "Created notes/2026/summary.md (64 lines, 503 B). Also created the folder notes/, notes/2026/.", note: "64 lines, 503 B" });
  expect(read(f, "notes/2026/summary.md")).toBe(lines(64));
  // Told to stop at the commit point, nothing is created at all.
  const g = folder({});
  expect(await call(g, "write", { path: "notes/summary.md", content: "x" }, { commit: async () => false })).toEqual({ ok: false, output: "Stopped before anything was changed." });
  expect(names(g)).toEqual([]);
  // A file failing after the commit says what was made.
  const h = folder({}, { failOn: { op: "close", path: "notes/summary.md", name: "QuotaExceededError" } });
  expect(await call(h, "write", { path: "notes/summary.md", content: "x" })).toEqual({ ok: false, output: "Created the folder notes/ and notes/summary.md, but could not write its text, so it is empty: There is no room left on the disk for notes/summary.md." });
  expect(await call(folder({ notes: "x" }), "write", { path: "notes/a.md", content: "x" })).toEqual({ ok: false, output: "notes is a file." });
});

test("write_says_created_when_nothing_existed", async () => {
  const f = folder({ "notes.md": "old\r\n", "win.md": new Uint8Array([0xef, 0xbb, 0xbf, 0x61, 0x0d, 0x0a]), chapters: {} });
  expect(await call(f, "write", { path: "new.md", content: "x\n", overwrite: true })).toEqual({ ok: true, output: "Created new.md (1 line, 2 B).", note: "1 line, 2 B" });
  expect(await call(f, "write", { path: "notes.md", content: "new\n" })).toEqual({ ok: false, output: "notes.md exists. Read it, then edit it, or write with overwrite true to replace it." });
  expect(await call(f, "write", { path: "notes.md", content: "new\nlines\n", overwrite: true })).toEqual({ ok: true, output: "Replaced notes.md (2 lines, 12 B).", note: "2 lines, 12 B" });
  // A CRLF file keeps CRLF, and a BOM stays.
  expect(read(f, "notes.md")).toBe("new\r\nlines\r\n");
  await call(f, "write", { path: "win.md", content: "b\n", overwrite: true });
  expect(read(f, "win.md")).toBe("﻿b\r\n");
  expect(await call(f, "write", { path: "chapters", content: "x", overwrite: true })).toEqual({ ok: false, output: "chapters is a folder." });
  expect(await call(f, "write", { path: "big.md", content: "x".repeat(256 * 1024 + 1) })).toEqual({ ok: false, output: "content can be at most 256 KB: write a smaller file, or several." });
});

test("write_never_creates_a_never_read_name", async () => {
  const f = folder({});
  for (const path of [".env", "config/.env.local", "keys/id_rsa", "secrets.json.bak", ".git/hooks/pre-commit", "x.pem", ".ＥＮＶ", "#.env#"]) {
    const r = await call(f, "write", { path, content: "X=1" });
    expect(r.ok, path).toBe(false);
    expect(r.output).toContain("is never read or changed");
  }
  for (const path of ["link.lnk", "desktop.ini", "a/b.URL"]) expect((await call(f, "write", { path, content: "x" })).output).toMatch(/^Chat does not create, change, move or delete shortcut files such as /);
  expect(names(f)).toEqual([]);
});

test("overwrite_refuses_a_file_with_a_hidden_key", async () => {
  const f = folder({ "config.py": `KEY = "${KEY}"\n`, "id.txt": PEM });
  expect(await call(f, "write", { path: "config.py", content: "KEY = None\n", overwrite: true })).toEqual({ ok: false, output: "config.py holds a key that was hidden from you, so it is not replaced whole; use edit around it." });
  expect(await call(f, "write", { path: "id.txt", content: "x", overwrite: true })).toEqual({ ok: false, output: "id.txt holds a private key, so it is never changed." });
  expect(read(f, "config.py")).toBe(`KEY = "${KEY}"\n`);
});

test("move_rules_with_and_without_move", async () => {
  for (const noMove of [false, true]) {
    const f = folder({ "a.tex": "A", old: {}, "b.tex": "B", "id.txt": PEM, chapters: {} }, { noMove });
    expect(await call(f, "move", { from: "a.tex", to: "old/2026/a.tex" })).toEqual({ ok: true, output: "Moved a.tex to old/2026/a.tex." });
    expect(read(f, "old/2026/a.tex")).toBe("A");
    expect(read(f, "a.tex")).toBeUndefined();
    expect(await call(f, "move", { from: "b.tex", to: "old/2026/a.tex" })).toEqual({ ok: false, output: "old/2026/a.tex already exists, so nothing was moved." });
    expect(await call(f, "move", { from: "chapters", to: "ch" })).toEqual({ ok: false, output: "Only files are moved: chapters is a folder." });
    expect(await call(f, "move", { from: "id.txt", to: "id2.txt" })).toEqual({ ok: false, output: "id.txt holds a private key, so it is never changed." });
    expect(await call(f, "move", { from: "b.tex", to: "Makefile" })).toEqual({ ok: false, output: "Makefile is a file that runs or configures programs, so a file is never moved there. Create it with write, so its text shows." });
    expect(await call(f, "move", { from: "b.tex", to: ".vscode/tasks.json" })).toMatchObject({ ok: false, output: expect.stringContaining("so a file is never moved there") });
    expect(await call(f, "move", { from: "b.tex", to: "B.TEX" })).toEqual({ ok: false, output: "from and to are the same path." });
    expect(await call(f, "move", { from: "b.tex", to: ".env" })).toMatchObject({ ok: false, output: ".env is never read or changed: .git, .env files and key files stay private." });
    expect(await call(f, "move", { from: "b.tex", to: "c.tex" }, { commit: async () => false })).toEqual({ ok: false, output: "Stopped before anything was changed." });
    expect(read(f, "b.tex")).toBe("B");
  }
  // Without move(), a copy that fails removes nothing.
  const f = folder({ "a.tex": "A" }, { noMove: true, failOn: { op: "close", path: "b.tex", name: "QuotaExceededError" } });
  expect(await call(f, "move", { from: "a.tex", to: "b.tex" })).toEqual({ ok: false, output: "a.tex was not moved: There is no room left on the disk for a.tex." });
  expect(names(f)).toEqual(["a.tex"]);
});

test("delete_files_and_empty_folders_only", async () => {
  const f = folder({ "draft.tex": "x", empty: {}, full: { "a.tex": "a" }, "id.txt": PEM });
  expect(await call(f, "delete", { path: "draft.tex" })).toEqual({ ok: true, output: "Deleted draft.tex." });
  expect(await call(f, "delete", { path: "empty" })).toEqual({ ok: true, output: "Deleted empty." });
  expect(await call(f, "delete", { path: "full" })).toEqual({ ok: false, output: "full is a folder with files in it; only files and empty folders are deleted." });
  expect(await call(f, "delete", { path: "id.txt" })).toEqual({ ok: false, output: "id.txt holds a private key, so it is never changed." });
  expect(await call(f, "delete", { path: "" })).toEqual({ ok: false, output: "Name a file, such as chapters/ch2.tex." });
  expect(await call(f, "delete", { path: "gone.tex" })).toEqual({ ok: false, output: "There is no gone.tex in thesis." });
  expect(await call(f, "delete", { path: "full/a.tex" }, { commit: async () => false })).toEqual({ ok: false, output: "Stopped before anything was changed." });
  expect(names(f)).toEqual(["full", "id.txt"]);
  expect(names(f, "full")).toEqual(["a.tex"]);
});

test("a_case_insensitive_disk_cannot_reach_a_secret", async () => {
  const f = folder({ ".env": "SECRET=1", id_rsa: "-----BEGIN OPENSSH PRIVATE KEY-----", keys: { ".ENV.local": "x" } }, { caseInsensitive: true });
  for (const path of [".ENV", "Id_Rsa", ".ｅｎｖ", "keys/.env.LOCAL", "ID_RSA~", ".Env.swp"]) {
    for (const tool of ["read", "delete"]) {
      const r = await call(f, tool, { path });
      expect(r.ok, `${tool} ${path}`).toBe(false);
      expect(r.output).toContain("is never read or changed");
    }
  }
  expect((await call(f, "search", { text: "SECRET" })).note).toBe("no matches");
  expect(read(f, ".env")).toBe("SECRET=1");
});

test("the_name_the_disk_gives_back_is_checked_too", async () => {
  // The disk opens .env, a key file and a hidden folder under other spellings.
  const f = folder({ ".env": "SECRET=1", id_rsa: "x", ".git": { config: "x" }, "a.tex": "a" }, { alias: { "envfile.txt": ".env", "notes.txt": "id_rsa", repo: ".git" } });
  const private_ = (path: string) => ({ ok: false, output: `${path} is never read or changed: .git, .env files and key files stay private.` });
  for (const path of ["envfile.txt", "notes.txt", "repo/config"]) {
    expect(await call(f, "read", { path })).toEqual(private_(path));
    expect(await call(f, "edit", { path, old_text: "x", new_text: "y" })).toEqual(private_(path));
    expect(await call(f, "write", { path, content: "y", overwrite: true })).toEqual(private_(path));
    expect(await call(f, "move", { from: path, to: "b.tex" })).toEqual(private_(path));
    expect(await call(f, "delete", { path })).toEqual(private_(path));
  }
  expect(await call(f, "list", { path: "repo" })).toEqual(private_("repo"));
  expect(await call(f, "delete", { path: "repo" })).toEqual(private_("repo"));
  expect(await call(f, "move", { from: "a.tex", to: "repo/a.tex" })).toEqual(private_("repo/a.tex"));
  expect(names(f)).toEqual([".env", ".git", "a.tex", "id_rsa"]);
  expect(read(f, ".env")).toBe("SECRET=1");
});

test("browser_errors_become_fixed_sentences", async () => {
  const cases: [string, string, Record<string, any>, string][] = [
    ["NotReadableError", "read", { path: "a.tex" }, "a.tex could not be read: it changed while being read, or it is only in the cloud."],
    ["NoModificationAllowedError", "edit", { path: "a.tex", old_text: "A", new_text: "B" }, "a.tex was not changed: a.tex is being changed by another program, so nothing was changed."],
    ["InvalidStateError", "edit", { path: "a.tex", old_text: "A", new_text: "B" }, "a.tex was not changed: a.tex changed on the person's computer during this call, so nothing was changed. Read it again."],
    ["QuotaExceededError", "edit", { path: "a.tex", old_text: "A", new_text: "B" }, "a.tex was not changed: There is no room left on the disk for a.tex."],
    ["SecurityError", "edit", { path: "a.tex", old_text: "A", new_text: "B" }, "a.tex was not changed: The browser refused to change a.tex."],
    ["NotFoundError", "read", { path: "a.tex" }, "There is no a.tex in thesis."],
    ["AbortError", "read", { path: "a.tex" }, "The browser could not do this (AbortError)."],
  ];
  for (const [name, tool, args, sentence] of cases) {
    const op = tool === "read" ? "getFile" : "close";
    const f = folder({ "a.tex": "A\n" }, { failOn: { op, path: "a.tex", name } });
    const r = await call(f, tool, args);
    expect(r, name).toEqual({ ok: false, output: sentence });
    expect(r.output).not.toContain("secret browser text");
    expect(read(f, "a.tex")).toBe("A\n");
  }
  const removed = folder({ "a.tex": "A\n" }, { failOn: { op: "removeEntry", path: "a.tex", name: "NoModificationAllowedError" } });
  expect(await call(removed, "delete", { path: "a.tex" })).toEqual({ ok: false, output: "a.tex is being changed by another program, so nothing was changed." });
  const moved = folder({ "a.tex": "A\n" }, { failOn: { op: "move", path: "a.tex", name: "UnknownError" } });
  expect(await call(moved, "move", { from: "a.tex", to: "b.tex" })).toEqual({ ok: false, output: "a.tex was not moved: The browser could not do this (UnknownError)." });
  // The folder itself is gone.
  const gone = folder({ "a.tex": "A\n" });
  gone.vanish();
  expect(await call(gone, "read", { path: "a.tex" })).toEqual({ ok: false, output: "thesis was moved or deleted on the person's computer." });
  expect(await call(folder({}), "levitate", {})).toEqual({ ok: false, output: "There is no folder tool named levitate." });
});

test("a_folder_holding_ssh_is_not_entered", async () => {
  const f = folder({ backup: { ".ssh": { id_ed25519: "x" }, "notes.txt": "gain", sub: { "a.txt": "gain" } }, "top.txt": "gain" });
  const refused = "is inside a folder that looks like a home folder (it holds .ssh), so it is not opened.";
  expect((await call(f, "read", { path: "backup/notes.txt" })).output).toBe(`backup/notes.txt ${refused}`);
  expect((await call(f, "read", { path: "backup/sub/a.txt" })).output).toBe(`backup/sub/a.txt ${refused}`);
  expect((await call(f, "write", { path: "backup/new.txt", content: "x" })).output).toBe(`backup/new.txt ${refused}`);
  expect((await call(f, "search", { text: "gain" })).output).toBe("top.txt:1: gain");
  // A folder whose top holds .aws is refused as a whole.
  const home = folder({ ".aws": { config: "x" }, "a.txt": "gain" });
  expect((await call(home, "read", { path: "a.txt" })).output).toBe(`a.txt is inside a folder that looks like a home folder (it holds .aws), so it is not opened.`);
  expect(names(f, "backup")).toEqual([".ssh", "notes.txt", "sub"]);
});

test("lost_permission_is_reported_as_not_open", async () => {
  const f = folder({ "a.tex": "A\n" });
  f.permission.read = "prompt";
  f.permission.readwrite = "prompt";
  await expect(call(f, "read", { path: "a.tex" })).rejects.toBeInstanceOf(PermissionLost);
  await expect(call(f, "list")).rejects.toBeInstanceOf(PermissionLost);
  // Write access taken back before anything is written: the call waits as well.
  const g = folder({ "a.tex": "A\n" });
  g.permission.readwrite = "denied";
  await expect(call(g, "edit", { path: "a.tex", old_text: "A", new_text: "B" })).rejects.toBeInstanceOf(PermissionLost);
  expect(read(g, "a.tex")).toBe("A\n");
  remove(g, "a.tex");
});
