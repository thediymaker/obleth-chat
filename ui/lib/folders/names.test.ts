import nameCases from "./name-cases.json";
import pathCases from "./path-cases.json";
import { escapedName, fold, invisible, neverRead, normalisePath, protectedPath, refuseRoot, shortcutPath, shown, unopenable } from "./names";
import { fakeFolder } from "./fake-fs";

test("names_follow_the_shared_cases", () => {
  expect(nameCases.length).toBeGreaterThan(100);
  for (const c of nameCases) {
    const last = c.name.slice(c.name.lastIndexOf("/") + 1);
    expect({ name: c.name, neverRead: neverRead(last), protected: protectedPath(c.name), shortcut: shortcutPath(c.name) }).toEqual(c);
  }
});

test("paths_follow_the_shared_cases", () => {
  expect(pathCases.length).toBeGreaterThan(50);
  for (const c of pathCases as { raw: string; rootOk: boolean; ok?: string; error?: string }[]) {
    const got = normalisePath(c.raw, c.rootOk);
    expect({ raw: c.raw, rootOk: c.rootOk, ...(got.ok ? { ok: got.path } : { error: got.error }) }).toEqual(c);
    if (got.ok) expect(got.parts.join("/")).toBe(got.path);
  }
  // What only a browser can be handed: no text at all, or half of a surrogate pair.
  expect(normalisePath(42, false)).toEqual({ ok: false, error: "Paths are text, such as chapters/ch2.tex." });
  expect(normalisePath({ path: "a" }, false)).toEqual({ ok: false, error: "Paths are text, such as chapters/ch2.tex." });
  expect(normalisePath("a\ud800b", false)).toEqual({ ok: false, error: "Paths cannot hold control or invisible characters." });
  expect(normalisePath(undefined, true)).toEqual({ ok: true, path: "", parts: [] });
  expect(normalisePath(null, false)).toEqual({ ok: false, error: "Name a file, such as chapters/ch2.tex." });
  // A long never-read path is named by its first 120 characters, as the server names it.
  const long = `${"a/".repeat(80)}.env`;
  const refused = normalisePath(long, false);
  expect(refused.ok).toBe(false);
  if (!refused.ok) expect(refused.error).toBe(`${long.slice(0, 120)} is never read or changed: .git, .env files and key files stay private.`);
});

test("folds_compatibility_and_case", () => {
  expect(fold(".ＥＮＶ")).toBe(".env");
  expect(fold("Kubeconfig")).toBe("kubeconfig");
  expect(fold("ſecrets.json")).toBe("secrets.json");
  expect(fold("ﬁle ﬂag ﬀ ﬃ ﬄ ﬅ ﬆ")).toBe("file flag ff ffi ffl st st");
  expect(fold(".htpaßwd")).toBe(".htpasswd");
  expect(fold("ıd_rsa")).toBe("id_rsa");
  expect(fold("ΟΔΟΣ")).toBe("οδοσ");
  expect(fold("é")).toBe("é");
  expect(fold("CAFÉ")).toBe(fold("café"));
  for (const name of [".ＥＮＶ", "Kubeconfig", "ſecrets.json", "ﬁle.key", ".htpaßwd", "ıd_rsa", "ID_RSA", "Id_Rsa"]) expect(neverRead(name)).toBe(true);
  expect(neverRead("résumé.tex")).toBe(false);
});

test("refuses_hidden_and_home_roots", async () => {
  expect(await refuseRoot(fakeFolder(".config", {}) as unknown as FileSystemDirectoryHandle)).toBe("Chat does not open hidden folders such as .config: pick a project folder.");
  expect(await refuseRoot(fakeFolder("．ssh", {}) as unknown as FileSystemDirectoryHandle)).toBe("Chat does not open hidden folders such as ．ssh: pick a project folder.");
  expect(await refuseRoot(fakeFolder("credentials", {}) as unknown as FileSystemDirectoryHandle)).toBe("Chat does not open hidden folders such as credentials: pick a project folder.");
  expect(await refuseRoot(fakeFolder("jdoe", { ".ssh": { config: "Host x" }, thesis: {} }) as unknown as FileSystemDirectoryHandle)).toBe("jdoe looks like a home folder (it holds .ssh). Pick a project folder inside it.");
  expect(await refuseRoot(fakeFolder("backup", { ".GNUPG": {} }) as unknown as FileSystemDirectoryHandle)).toBe("backup looks like a home folder (it holds .gnupg). Pick a project folder inside it.");
  expect(await refuseRoot(fakeFolder("thesis", { chapters: {}, ".git": {}, ".env": "X=1" }) as unknown as FileSystemDirectoryHandle)).toBeNull();
});

test("escapes_names_with_invisible_characters", () => {
  expect(escapedName("a\nb.tex")).toBe("a\\u{000A}b.tex");
  expect(escapedName("gpj.‮txt")).toBe("gpj.\\u{202E}txt");
  expect(escapedName("x\\u{000A}")).toBe("x\\u{005C}u{000A}");
  expect(escapedName("tag\u{E0041}")).toBe("tag\\u{E0041}");
  expect(shown("a​b ")).toBe("a⟨U+200B⟩b⟨U+2028⟩");
  expect(shown("plain café")).toBe("plain café");
  // Characters that draw nothing, or a blank, though they are letters or marks to a program.
  for (const cp of [0x34f, 0x115f, 0x1160, 0x17b4, 0x180b, 0x180f, 0x2065, 0x2800, 0x3164, 0xfe00, 0xfe0f, 0xffa0, 0xe0100, 0xe01ef]) {
    expect(invisible(cp)).toBe(true);
    expect(unopenable(`a${String.fromCodePoint(cp)}b.tex`)).toBe(true);
  }
  expect(invisible(0x9)).toBe(true);
  expect(invisible(0xa0)).toBe(false);
  expect(invisible(0xfeff)).toBe(true);
  for (const name of ["a\nb", "a\\b", "c:x", "name ", "name.", "CREDEN~1.JSO", "x".repeat(256), "‮abc"]) expect(unopenable(name)).toBe(true);
  for (const name of ["ch2.tex", "a~b", "résumé.tex", "a b"]) expect(unopenable(name)).toBe(false);
});
