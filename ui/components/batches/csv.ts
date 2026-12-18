// Reads a spreadsheet saved as CSV or TSV into rows of cells, in the browser, so a
// batch can show its columns and prompts before anything is sent.

/** The delimiter the first line uses most: comma, tab or semicolon. */
export function detectDelimiter(text: string): string {
  const firstLine = text.slice(0, text.search(/\r?\n/) === -1 ? text.length : text.search(/\r?\n/));
  let best = ",";
  let count = -1;
  for (const d of [",", "\t", ";"]) {
    let n = 0;
    let quoted = false;
    for (const c of firstLine) {
      if (c === '"') quoted = !quoted;
      else if (c === d && !quoted) n += 1;
    }
    if (n > count) {
      best = d;
      count = n;
    }
  }
  return best;
}

/**
 * Rows of cells from CSV text (RFC 4180: quoted cells may hold delimiters, line
 * breaks and doubled quotes). A leading byte order mark is dropped, and so are
 * empty lines at the end.
 */
export function parseCsv(input: string, delimiter = detectDelimiter(input)): string[][] {
  const text = input.charCodeAt(0) === 0xfeff ? input.slice(1) : input;
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = "";
  let quoted = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '"') {
        if (text[i + 1] === '"') {
          cell += '"';
          i++;
        } else quoted = false;
      } else cell += c;
    } else if (c === '"' && cell === "") {
      quoted = true;
    } else if (c === delimiter) {
      row.push(cell);
      cell = "";
    } else if (c === "\n" || c === "\r") {
      if (c === "\r" && text[i + 1] === "\n") i++;
      row.push(cell);
      rows.push(row);
      row = [];
      cell = "";
    } else cell += c;
  }
  if (cell !== "" || row.length) {
    row.push(cell);
    rows.push(row);
  }
  while (rows.length && rows[rows.length - 1].every((c) => c === "")) rows.pop();
  return rows;
}

export interface Sheet {
  columns: string[];
  rows: string[][];
}

/** The most columns a batch may have, as the server allows. */
export const MAX_COLUMNS = 200;

/** How many columns the widest row of a parsed file has. */
export function widthOf(cells: string[][]): number {
  return cells.reduce((w, r) => Math.max(w, r.length), 0);
}

/**
 * Columns and rows of a parsed file. With `headers`, the first row names the
 * columns (blank or repeated names get a number no other column has); without,
 * they are named column_1, column_2 and so on. Short rows stay short: a missing
 * cell is empty, here and on the server.
 */
export function toSheet(cells: string[][], headers: boolean): Sheet {
  const first = headers ? cells[0] ?? [] : [];
  const named = Array.from({ length: widthOf(cells) }, (_, i) => (first[i] ?? "").trim().replace(/[{}]/g, "") || `column_${i + 1}`);
  // A number added to a repeated name never makes a name the file already has.
  const inFile = new Set(named);
  const used = new Set<string>();
  const columns = named.map((name) => {
    let unique = name;
    for (let n = 2; used.has(unique) || (unique !== name && inFile.has(unique)); n++) unique = `${name}_${n}`;
    used.add(unique);
    return unique;
  });
  return { columns, rows: headers ? cells.slice(1) : cells };
}

/** `template` with each `{column}` replaced by the row's value, as the server does. */
export function renderPrompt(template: string, columns: string[], row: string[]): string {
  const index = new Map(columns.map((c, i) => [c, i]));
  return template.replace(/\{([^{}]+)\}/g, (whole, name: string) => (index.has(name) ? row[index.get(name)!] ?? "" : whole));
}

/** Placeholders in `template` that name no column. */
export function unknownPlaceholders(template: string, columns: string[]): string[] {
  const known = new Set(columns);
  const found = new Set<string>();
  for (const m of template.matchAll(/\{([^{}]+)\}/g)) if (!known.has(m[1])) found.add(m[1]);
  return [...found];
}

/** Columns `template` uses. */
export function usedColumns(template: string, columns: string[]): string[] {
  return columns.filter((c) => template.includes(`{${c}}`));
}
