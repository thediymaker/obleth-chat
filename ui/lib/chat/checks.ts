// Source checks of words selected in a reply (api/src/check): where the words are, so a
// check's mark goes back on them when the chat is opened again, and how a result is
// worded and coloured. A statement reads as verified (green) only when code verified it:
// quoted words found in a source (ignoring case, spacing and the styles of quotation
// marks, apostrophes and dashes), or a number that matches its run. A
// model's reading backed by words found in a source is amber, beside the passage; not
// found is neutral, never red.

export type CheckOutcome = "quote_found" | "quote_missing" | "run_matches" | "run_differs" | "found" | "contradicted" | "not_found" | "no_sources";

export interface CheckSource {
  kind: "attachment" | "document" | "runs";
  id: string;
  name: string;
  page?: number | null;
  section?: string | null;
}

export interface CheckFinding {
  kind: "quote" | "reading" | "run";
  found?: boolean;
  quote?: string;
  source?: CheckSource;
  passage?: { before: string; match: string; after: string } | null;
  // A number compared with a run.
  run?: number;
  name?: string;
  written?: string;
  printed?: { run: number; value: string }[];
  matches?: boolean;
  problem?: string | null;
}

export interface Check {
  id: string;
  messageId: string;
  statement: string;
  prefix: string;
  suffix: string;
  position: number;
  status: "running" | "done" | "failed";
  outcome: CheckOutcome | null;
  result: { findings?: CheckFinding[]; reading?: string; setAside?: number; searched?: string[]; unread?: string[]; passages?: number };
  error?: string | null;
  model?: string | null;
  createdAt?: string;
  finishedAt?: string | null;
}

export const checksKey = (chatId: string) => ["checks", chatId] as const;
export const checksPath = (chatId: string) => `/api/conversations/${encodeURIComponent(chatId)}/checks`;

/** The fewest and most characters one check takes, as the server counts them. */
export const MIN_CHECK = 3;
export const MAX_CHECK = 2000;
/** Characters kept each side of the words to place them again. */
const SIDE = 32;

// ---- Where the words are ----

/** Text that is not part of what a reply says: buttons, labels and drawings. */
const SKIP = "button, svg, script, style, .code-label, .katex-mathml, [data-check-skip]";

/** The text nodes of a reply, in order, without those in SKIP. */
export function textNodes(root: Node): Text[] {
  const out: Text[] = [];
  const doc = root.ownerDocument || (root as Document);
  const walker = doc.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!(node.parentElement?.closest(SKIP) && root.contains(node.parentElement.closest(SKIP)))) out.push(node as Text);
  }
  return out;
}

/** Text without its white space, which differs between the drawn reply and a selection. */
export const compact = (text: string) => text.replace(/\s+/g, "");

/** What to send for words selected in a reply: the words, a little of the reply each
 *  side of them, and how far into the reply they start, all without white space. */
export function anchorOf(root: Element, range: Range) {
  const nodes = textNodes(root);
  // The reply's text in a range, from the text nodes it runs through.
  const read = (r: Range) =>
    nodes
      .filter((node) => r.intersectsNode(node))
      .map((node) => node.data.slice(node === r.startContainer ? r.startOffset : 0, node === r.endContainer ? r.endOffset : node.data.length))
      .join("");
  const before = document.createRange(),
    after = document.createRange();
  before.selectNodeContents(root);
  before.setEnd(range.startContainer, range.startOffset);
  after.selectNodeContents(root);
  after.setStart(range.endContainer, range.endOffset);
  const pre = compact(read(before));
  return { statement: read(range).replace(/\s+/g, " ").trim(), prefix: pre.slice(-SIDE), suffix: compact(read(after)).slice(0, SIDE), position: pre.length };
}

/** Where a check's words start in a reply's text without white space: among the places
 *  the words appear, the one whose text before and after matches best, then the one
 *  nearest where they were. -1 when they are not there. */
export function locate(text: string, check: Pick<Check, "statement" | "prefix" | "suffix" | "position">) {
  const words = compact(check.statement);
  if (!words) return -1;
  let best = -1,
    bestScore = -1,
    bestDistance = Infinity;
  for (let at = text.indexOf(words); at >= 0; at = text.indexOf(words, at + 1)) {
    let score = 0;
    const prefix = compact(check.prefix || ""),
      suffix = compact(check.suffix || "");
    while (score < prefix.length && text[at - 1 - score] === prefix[prefix.length - 1 - score]) score++;
    let s = 0;
    while (s < suffix.length && text[at + words.length + s] === suffix[s]) s++;
    score += s;
    const distance = Math.abs(at - (check.position || 0));
    if (score > bestScore || (score === bestScore && distance < bestDistance)) [best, bestScore, bestDistance] = [at, score, distance];
  }
  return best;
}

/** The reply's HTML with each check's words wrapped in a mark that opens its result.
 *  Checks whose words are not found, or overlap an earlier one's, get no mark. */
export function markChecks(html: string, checks: Check[]): string {
  if (!checks.length || typeof document === "undefined") return html;
  const template = document.createElement("template");
  template.innerHTML = html;
  const nodes = textNodes(template.content);
  // Each character of the compact text: its node and offset there.
  const where: [number, number][] = [];
  let text = "";
  nodes.forEach((node, n) => {
    const data = node.data;
    for (let i = 0; i < data.length; i++)
      if (!/\s/.test(data[i]!)) {
        text += data[i];
        where.push([n, i]);
      }
  });
  const taken: [number, number][] = [];
  const pieces = new Map<number, { from: number; to: number; check: Check }[]>();
  for (const check of checks) {
    const at = locate(text, check);
    if (at < 0) continue;
    const end = at + compact(check.statement).length;
    if (taken.some(([a, b]) => at < b && end > a)) continue;
    taken.push([at, end]);
    // One piece per text node the words run through, the space between them included.
    const [first, start] = where[at]!,
      [last, stop] = where[end - 1]!;
    for (let n = first; n <= last; n++) {
      const from = n === first ? start : 0,
        to = n === last ? stop + 1 : nodes[n]!.data.length;
      if (to <= from) continue;
      const list = pieces.get(n) || [];
      list.push({ from, to, check });
      pieces.set(n, list);
    }
  }
  for (const [n, list] of pieces) {
    const node = nodes[n]!;
    // From the end, so the earlier offsets stay where they were.
    for (const { from, to, check } of list.sort((a, b) => b.from - a.from)) {
      const range = document.createRange();
      range.setStart(node, from);
      range.setEnd(node, to);
      const mark = document.createElement("mark");
      mark.dataset.check = check.id;
      mark.dataset.tone = toneOf(check);
      mark.setAttribute("tabindex", "0");
      mark.setAttribute("role", "button");
      mark.setAttribute("aria-label", `Source check: ${headline(check)}`);
      range.surroundContents(mark);
    }
  }
  return template.innerHTML;
}

// ---- How a result reads ----

/** now: checking; verified: code established it; reading: a model's reading of a passage
 *  in which its quoted words were found, or a number that does not match; none: nothing
 *  found or failed. */
export type CheckTone = "now" | "verified" | "reading" | "none";

export function toneOf(check: Pick<Check, "status" | "outcome">): CheckTone {
  if (check.status === "running") return "now";
  if (check.status === "failed") return "none";
  switch (check.outcome) {
    case "quote_found":
    case "run_matches":
      return "verified";
    case "found":
    case "contradicted":
    case "run_differs":
      return "reading";
    default:
      return "none";
  }
}

const runOf = (check: Check) => {
  const f = (check.result.findings || []).find((x) => x.kind === "run" && (check.outcome === "run_matches" ? x.matches : !x.matches));
  return f?.printed?.[0]?.run ?? f?.run;
};

/** The result in a few words. */
export function headline(check: Check): string {
  if (check.status === "running") return "Checking…";
  if (check.status === "failed") return "The check did not finish";
  const run = runOf(check);
  switch (check.outcome) {
    case "quote_found":
      return "Quoted words found in a source";
    case "quote_missing":
      return "Quoted words not found in this chat’s sources";
    case "run_matches":
      return run != null ? `Matches run ${run}` : "Matches the runs";
    case "run_differs":
      return run != null ? `Does not match run ${run}` : "Does not match the runs";
    case "found":
      return "Found in a source";
    case "contradicted":
      return "A source says otherwise";
    case "no_sources":
      return "This chat has no sources to check against";
    default:
      return "Not found in this chat’s sources";
  }
}

/** Where in a source: its page or section. */
export function placeOf(source: CheckSource | undefined): string {
  if (!source) return "";
  if (source.page != null) return `page ${source.page}`;
  return source.section || "";
}

/** How quoted words are matched (api/src/notebook/quotes.rs, normalize). */
const MATCHING = ", ignoring case, spacing and the styles of quotation marks, apostrophes and dashes";

/** What the result established, and what it did not, in plain words. */
export function explanation(check: Check): string {
  if (check.status === "running") return "Chat is looking through this chat’s sources. You can keep reading.";
  if (check.status === "failed") return check.error || "Something went wrong. Check it again.";
  const first = (check.result.findings || [])[0];
  const where = first?.source ? `${first.source.name}${placeOf(first.source) ? `, ${placeOf(first.source)}` : ""}` : "a source";
  const asideNote = check.result.setAside ? ` A model pointed to a passage, but its quoted words are not in that source, so its reading was set aside.` : "";
  switch (check.outcome) {
    case "quote_found":
      return `Chat found the quoted words in this chat’s sources${MATCHING}. That shows they are in the source, not who said them or that they are right.`;
    case "quote_missing":
      return `Chat looked for the quoted words in this chat’s sources${MATCHING}, and did not find them. That does not mean they were never said.`;
    case "run_matches":
      return "Chat compared the number with what the run printed. It matches at the digits written.";
    case "run_differs":
      return "Chat compared the number with what the run printed, and it does not match.";
    case "found":
      return `A model read this passage as backing the statement, and Chat found the quoted words in ${where}. This shows where the statement comes from, not that it is true. Read the passage to judge.`;
    case "contradicted":
      return `A model read this passage as saying otherwise, and Chat found the quoted words in ${where}. Read the passage to judge.`;
    case "no_sources":
      return "It has no attached files, knowledge collections or research runs. Ask the model to find sources, or add some to the chat.";
    default:
      return `Nothing in this chat’s sources backed it. That does not mean it is false.${asideNote}`;
  }
}

/** A statement in quotation marks, unless it already is one. */
export const inQuotes = (statement: string) => (/^["“„«].*["”“»]$/s.test(statement.trim()) ? statement.trim() : `“${statement.trim()}”`);

/** The ordinary message that asks the model to find sources for a statement. */
export const askForSources = (statement: string) =>
  `Find sources for this statement and say where each comes from:\n\n${statement
    .split("\n")
    .map((l) => `> ${l}`)
    .join("\n")}`;
