import { compileGlob } from "./glob";

const REFUSED = "That glob is not allowed: use names with *, ?, ** and {a,b}, at most 16 stars.";

test("a_glob_without_slash_matches_names_at_any_depth", () => {
  const g = compileGlob("*.tex", false);
  expect(g.slash).toBe(false);
  // Search hands a glob without / the file's name, wherever the file is.
  expect(g.matches("ch2.tex")).toBe(true);
  expect(g.matches("ch2.texx")).toBe(false);
  expect(g.matches("refs.bib")).toBe(false);
  expect(compileGlob("ch?.tex", false).matches("ch2.tex")).toBe(true);
  expect(compileGlob("ch?.tex", false).matches("ch12.tex")).toBe(false);
});

test("a_glob_with_slash_matches_below_path", () => {
  const one = compileGlob("chapters/*.tex", false);
  expect(one.slash).toBe(true);
  expect(one.matches("chapters/ch2.tex")).toBe(true);
  expect(one.matches("chapters/old/ch2.tex")).toBe(false);
  expect(one.matches("ch2.tex")).toBe(false);
  const deep = compileGlob("chapters/**/*.md", false);
  expect(deep.matches("chapters/notes.md")).toBe(true);
  expect(deep.matches("chapters/a/notes.md")).toBe(true);
  expect(deep.matches("chapters/a/b/c/notes.md")).toBe(true);
  expect(deep.matches("chapters/a/notes.tex")).toBe(false);
  expect(deep.matches("other/notes.md")).toBe(false);
  expect(compileGlob("chapters/**", false).matches("chapters/a/b.tex")).toBe(true);
  expect(compileGlob("**/*.bib", false).matches("refs.bib")).toBe(true);
  expect(compileGlob("**/*.bib", false).matches("a/b/refs.bib")).toBe(true);
});

test("stars_never_cross_slash_and_double_stars_do", () => {
  expect(compileGlob("a*b", false).matches("a/b")).toBe(false);
  expect(compileGlob("a*b", false).matches("axxb")).toBe(true);
  expect(compileGlob("a?b", false).matches("a/b")).toBe(false);
  expect(compileGlob("a**b", false).matches("a/x/b")).toBe(true);
  expect(compileGlob("*", false).matches("x/y")).toBe(false);
  expect(compileGlob("**", false).matches("x/y")).toBe(true);
  expect(compileGlob("*/*.tex", false).matches("a/b.tex")).toBe(true);
  expect(compileGlob("*/*.tex", false).matches("a/b/c.tex")).toBe(false);
});

test("braces_alternate", () => {
  const g = compileGlob("*.{tex,bib}", false);
  expect(g.matches("ch2.tex")).toBe(true);
  expect(g.matches("refs.bib")).toBe(true);
  expect(g.matches("notes.md")).toBe(false);
  expect(compileGlob("{chapters,appendix}/*.tex", false).matches("appendix/a.tex")).toBe(true);
  expect(compileGlob("ch{,2}.tex", false).matches("ch.tex")).toBe(true);
  expect(compileGlob("ch{,2}.tex", false).matches("ch2.tex")).toBe(true);
  expect(compileGlob("{a,b}{c,d}", false).matches("bd")).toBe(true);
  // Characters that mean something elsewhere are themselves here.
  expect(compileGlob("[ab].tex", false).matches("[ab].tex")).toBe(true);
  expect(compileGlob("[ab].tex", false).matches("a.tex")).toBe(false);
});

test("ignore_case", () => {
  expect(compileGlob("*.TEX", true).matches("Ch2.tex")).toBe(true);
  expect(compileGlob("*.TEX", false).matches("Ch2.tex")).toBe(false);
  expect(compileGlob("Chapters/*.{Tex,BIB}", true).matches("chapters/REFS.bib")).toBe(true);
});

test("unclosed_nested_or_too_many_braces_or_stars_are_refused", () => {
  const refused = ["*.{tex,bib", "{a,{b,c}}", "a}", "*".repeat(17), "**/**/**/**/**/**/**/**/**", `{${Array.from({ length: 33 }, (_, i) => `a${i}`).join(",")}}`, `{${Array.from({ length: 20 }, (_, i) => `a${i}`).join(",")}}/{${Array.from({ length: 13 }, (_, i) => `b${i}`).join(",")}}`, "/etc/*", "../*.tex", "a/../b", "a\\b", "c:*", "a‮b", "x\ny", "a".repeat(257)];
  for (const glob of refused) expect(() => compileGlob(glob, false), glob).toThrow(REFUSED);
  for (const glob of ["*".repeat(16), `{${Array.from({ length: 32 }, (_, i) => `a${i}`).join(",")}}`, "a".repeat(256), "..x/*.tex"]) expect(() => compileGlob(glob, false)).not.toThrow();
});

test("a_pathological_glob_finishes_fast", () => {
  const g = compileGlob("*a*a*a*a*a*a*a*a*a*a*a*a*b", false);
  const path = "a".repeat(4000);
  const started = performance.now();
  expect(g.matches(path)).toBe(false);
  expect(compileGlob("**a**a**a**a**a**a**a**b", false).matches(`${"a/".repeat(2000)}c`)).toBe(false);
  expect(performance.now() - started).toBeLessThan(2000);
  expect(g.matches(`${path}b`)).toBe(true);
});
