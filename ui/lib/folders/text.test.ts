import diffCases from "./diff-cases.json";
import { hiddenKeys, hideKeys, holdsPrivateKey, KEY_MARK, lineDiff, numbered, sniff } from "./text";

const utf8 = (text: string) => new TextEncoder().encode(text);

test("sniffs_bom_utf16_windows1252_and_binary", () => {
  const plain = sniff(utf8("a\r\nb\r\n"), "a.txt");
  expect(plain).toEqual({ kind: "text", text: "a\r\nb\r\n", encoding: "utf-8", bom: false, eol: "\r\n" });
  expect(sniff(new Uint8Array([0xef, 0xbb, 0xbf, ...utf8("é\n")]), "b.txt")).toEqual({ kind: "text", text: "é\n", encoding: "utf-8", bom: true, eol: "\n" });
  expect(sniff(new Uint8Array([0xef, 0xbb, 0xbf, 0xff, 0x41]), "c.txt", 5)).toEqual({ kind: "binary", sentence: "c.txt is not a text file (5 B); only text files are read in this version." });
  expect(sniff(new Uint8Array([0xff, 0xfe, 0x68, 0x00, 0x69, 0x00, 0x0a, 0x00]), "le.txt")).toMatchObject({ kind: "text", text: "hi\n", encoding: "utf-16le" });
  expect(sniff(new Uint8Array([0xfe, 0xff, 0x00, 0x68, 0x00, 0x69]), "be.txt")).toMatchObject({ kind: "text", text: "hi", encoding: "utf-16be" });
  expect(sniff(new Uint8Array([0x63, 0x61, 0x66, 0xe9, 0x0a]), "w.txt")).toMatchObject({ kind: "text", text: "café\n", encoding: "windows-1252" });
  expect(sniff(new Uint8Array([0x93, 0x71, 0x94]), "q.txt")).toMatchObject({ text: "“q”", encoding: "windows-1252" });
  const png = new Uint8Array(2048);
  png.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  expect(sniff(png, "figures/plot.png")).toEqual({ kind: "binary", sentence: "figures/plot.png is a PNG picture (2.0 KB); pictures are not read in this version." });
  expect(sniff(new Uint8Array([0xff, 0xd8, 0xff, 0xe0]), "x.jpg")).toMatchObject({ sentence: expect.stringContaining("is a JPEG picture") });
  expect(sniff(utf8("GIF89a"), "x.gif")).toMatchObject({ sentence: expect.stringContaining("is a GIF picture") });
  expect(sniff(new Uint8Array([0x52, 0x49, 0x46, 0x46, 1, 2, 3, 4, 0x57, 0x45, 0x42, 0x50]), "x.webp")).toMatchObject({ sentence: expect.stringContaining("is a WebP picture") });
  expect(sniff(new Uint8Array([0x52, 0x49, 0x46, 0x46, 1, 2, 0, 0, 0x57, 0x41, 0x56, 0x45]), "x.wav")).toMatchObject({ kind: "binary", sentence: expect.stringContaining("is not a text file") });
  expect(sniff(utf8("%PDF-1.7\n"), "paper.pdf", 300_000)).toEqual({ kind: "binary", sentence: "paper.pdf is a PDF (293.0 KB); only text files are read in this version." });
  expect(sniff(new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0, 0]), "draft.docx")).toEqual({ kind: "binary", sentence: "draft.docx is a ZIP file (also Word, Excel and PowerPoint files) (6 B); only text files are read in this version." });
  expect(sniff(new Uint8Array([0x41, 0x00, 0x42]), "x.bin")).toMatchObject({ kind: "binary", sentence: "x.bin is not a text file (3 B); only text files are read in this version." });
});

const b64 = (text: string) => btoa(text);

test("private_keys_by_marker_base64_putty_age_and_jwk", () => {
  const pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA0Z3VS5JJcds3xfn\n-----END RSA PRIVATE KEY-----\n";
  expect(holdsPrivateKey(pem)).toBe(true);
  expect(holdsPrivateKey("-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n")).toBe(true);
  // A PEM after a comment line, as base64: "PRIVATE KEY" lands at another alignment.
  for (const prefix of ["", "#", "# k", "# key\n", "# my server key\n"]) {
    const encoded = b64(`${prefix}-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END PRIVATE KEY-----\n`);
    expect(holdsPrivateKey(`backup: ${encoded}\n`)).toBe(true);
  }
  // Base64 split across lines, as tools wrap it at 64 or 76 characters.
  const wrapped = b64("-----BEGIN EC PRIVATE KEY-----\nMHcCAQEEIBkg\n-----END EC PRIVATE KEY-----\n").replace(/(.{7})/g, "$1\r\n");
  expect(holdsPrivateKey(wrapped)).toBe(true);
  // A pkcs12 dump, as openssl pkcs12 -info prints it.
  expect(holdsPrivateKey("Bag Attributes\n    localKeyID: 01 02\nKey Attributes: <No Attributes>\n-----BEGIN ENCRYPTED PRIVATE KEY-----\nMIIFHDBOBgkqhkiG9w0BBQ0w\n-----END ENCRYPTED PRIVATE KEY-----\n")).toBe(true);
  expect(holdsPrivateKey("-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBF\n")).toBe(true);
  expect(holdsPrivateKey("PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: none\n")).toBe(true);
  expect(holdsPrivateKey("# created: 2026-12-20\nAGE-SECRET-KEY-1QQPQZRFR7ZZ2WCV\n")).toBe(true);
  expect(holdsPrivateKey('{"kty":"EC","crv":"P-256","x":"f83O","y":"x_FE","d":"jpsQ"}')).toBe(true);
  expect(holdsPrivateKey('{\n  "kty": "RSA",\n  "n": "0vx7",\n  "e": "AQAB",\n  "d" : "X4cT"\n}')).toBe(true);
  // A public JSON Web Key, a public key and prose about keys pass.
  expect(holdsPrivateKey('{"kty":"EC","crv":"P-256","x":"f83O","y":"x_FE"}')).toBe(false);
  expect(holdsPrivateKey("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMq jdoe@studio\n")).toBe(false);
  expect(holdsPrivateKey("-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYI\n-----END PUBLIC KEY-----\n")).toBe(false);
  expect(holdsPrivateKey("Never commit a private key to the repository.\n")).toBe(false);
});

test("keys_are_hidden_with_spans", () => {
  const keys = [
    "AKIAABCDEFGHIJKLMNOP",
    "ASIAABCDEFGHIJKLMNOP",
    `ghp_${"a".repeat(36)}`,
    `gho_${"B1".repeat(20)}`,
    `github_pat_${"x_".repeat(11)}`,
    `sk-${"q".repeat(24)}`,
    `sk-proj-${"Ab_".repeat(10)}`,
    "xoxb-1234567890-abc",
    `obb_${"z".repeat(20)}`,
  ];
  for (const key of keys) {
    const text = `KEY = "${key}"\n`;
    const { text: hidden, spans } = hideKeys(text);
    expect(hidden).toBe(`KEY = "${KEY_MARK}"\n`);
    expect(spans).toEqual([[7, 7 + key.length]]);
    expect(text.slice(spans[0][0], spans[0][1])).toBe(key);
  }
  const two = hideKeys(`a AKIAABCDEFGHIJKLMNOP b sk-${"1".repeat(20)}`);
  expect(two.text).toBe(`a ${KEY_MARK} b ${KEY_MARK}`);
  expect(two.spans).toEqual([[2, 22], [25, 48]]);
  // Prose and names that only contain a prefix stay as they are.
  for (const text of ["risk-assessment-framework-for-the-lab", "task-management-system-for-everyone", "XAKIAABCDEFGHIJKLMNOP", "my_ghp_" + "a".repeat(36), "sk-short", "AKIA1234"]) expect(hideKeys(text)).toEqual({ text, spans: [] });
});

test("keys_after_an_escape_written_in_the_text_are_hidden", () => {
  const key = `sk-${"a".repeat(24)}`;
  // A notebook or JSON file holds \\n, \\r and \\t as two characters; an address holds %3D.
  for (const before of ["K=\\n", "K=\\r", "K=\\t", "https://example.com/?k%3D", "https://example.com/?k%3d", "a%20"]) {
    expect(hideKeys(`${before}${key}"`), before).toEqual({ text: `${before}${KEY_MARK}"`, spans: [[before.length, before.length + key.length]] });
    expect(hiddenKeys(`${before}ASIAABCDEFGHIJKLMNOP.`)).toEqual(["ASIAABCDEFGHIJKLMNOP"]);
  }
  // A letter that is no escape still guards words that only contain a prefix.
  expect(hiddenKeys("\\task-management-system-for-everyone and C:\\risk-assessment-framework-for-all")).toEqual([]);
});

test("the_value_given_to_an_aws_secret_access_key_is_hidden", () => {
  const secret = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
  const cases: [string, string][] = [
    ["aws_secret_access_key = ", "\n"],
    ["AWS_SECRET_ACCESS_KEY=", "\nREGION=x"],
    ["export AWS_SECRET_ACCESS_KEY='", "'"],
    ["Aws_Secret_Access_Key: ", "\r\nnext"],
    ['{"aws_secret_access_key": "', '", "region": "x"}'],
    ['"source": ["{\\"aws_secret_access_key\\": \\"', '\\"}"]'],
    ['os.environ["AWS_SECRET_ACCESS_KEY"] = "', '"'],
    ["'aws_secret_access_key' => '", "',"],
    ['aws_secret_access_key: str = "', '"'],
    ['client("s3", aws_secret_access_key="', '", region_name="x")'],
  ];
  for (const [before, after] of cases) {
    const { text, spans } = hideKeys(before + secret + after);
    expect(text).toBe(before + KEY_MARK + after);
    expect(spans).toEqual([[before.length, before.length + secret.length]]);
  }
  // A quoted value goes whole, whatever it holds, and a key of another shape in it counts once.
  expect(hideKeys('aws_secret_access_key = "two words, and; more"').text).toBe(`aws_secret_access_key = "${KEY_MARK}"`);
  expect(hideKeys(`aws_secret_access_key=x-sk-${"1".repeat(30)}-y`).text).toBe(`aws_secret_access_key=${KEY_MARK}`);
  // The name alone, or an empty value, hides nothing, and the next line is not its value.
  for (const text of ["Set aws_secret_access_key in the profile.\n", 'aws_secret_access_key = ""\n', "aws_secret_access_key =\nregion = x\n"]) expect(hideKeys(text)).toEqual({ text, spans: [] });
  const both = "aws_access_key_id = AKIAABCDEFGHIJKLMNOP\naws_secret_access_key = abc/def\n";
  expect(hiddenKeys(both)).toEqual(["AKIAABCDEFGHIJKLMNOP", "abc/def"]);
});

test("numbered_windows_and_their_end_lines", () => {
  const text = Array.from({ length: 10 }, (_, i) => `line ${i + 1}`).join("\n") + "\n";
  expect(numbered(text, 1, 3)).toEqual({ ok: true, output: "1: line 1\n2: line 2\n3: line 3\n(Showing lines 1-3 of 10. Use offset=4 to read on.)", note: "lines 1 to 3, 21 B" });
  expect(numbered(text, 9, 400)).toEqual({ ok: true, output: "9: line 9\n10: line 10\n(End of file, 10 lines.)", note: "lines 9 to 10, 15 B" });
  expect(numbered(text, 11, 5)).toEqual({ ok: false, output: "The file has only 10 lines; use a smaller offset." });
  expect(numbered("", 1, 400)).toEqual({ ok: true, output: "(The file is empty.)", note: "empty" });
  expect(numbered("a\r\nb", 1, 400).output).toBe("1: a\n2: b\n(End of file, 2 lines.)");
  const long = numbered("x".repeat(2500), 1, 1);
  expect(long.output).toBe(`1: ${"x".repeat(2000)}… (line shortened)\n(End of file, 1 line.)`);
  expect(numbered("only\n", 5, 1)).toEqual({ ok: false, output: "The file has only 1 line; use a smaller offset." });
  // The start of a longer file: its last line is not called the end.
  expect(numbered(text, 9, 400, true).output).toBe("9: line 9\n10: line 10\n(Showing lines 9-10 of 10+.)");
  expect(numbered(text, 1, 2, true).output).toBe("1: line 1\n2: line 2\n(Showing lines 1-2 of 10+. Use offset=3 to read on.)");
  expect(numbered(text, 11, 5, true)).toEqual({ ok: false, output: "Only the first 10 lines of the file can be read; use a smaller offset." });
  // A window stops before 32 KB of output, and says where to go on.
  const wide = Array.from({ length: 2000 }, () => "y".repeat(100)).join("\n");
  const window = numbered(wide, 1, 2000);
  expect(window.ok && new TextEncoder().encode(window.output).length).toBeLessThan(32 * 1024);
  expect(window.output).toMatch(/\(Showing lines 1-3\d\d of 2000\. Use offset=3\d\d to read on\.\)$/);
});

test("line_diffs_match_the_shared_cases", () => {
  expect(diffCases.length).toBeGreaterThanOrEqual(7);
  for (const c of diffCases) {
    expect(lineDiff(c.old, c.new)).toEqual({ added: c.added, removed: c.removed, lines: c.lines });
    // Two texts that differ always show a changed line.
    expect(c.added + c.removed > 0).toBe(c.old !== c.new);
  }
});
