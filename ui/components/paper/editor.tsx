"use client";

// The Paper tab's editor: CodeMirror 6 with TeX or Markdown highlighting, loaded only
// on this tab. Line numbers, search, Ctrl-S / ⌘S saves, Ctrl-Alt-N / ⌘⌥N inserts a
// run's number, the build's problems marked on their lines, comments' words marked in
// the text, and lines whose numbers are tied to runs marked quietly. The text is the
// person's own: nobody else types into it.

import { useEffect, useRef } from "react";
import { cn } from "@/lib/utils";

export interface EditorMark {
  id: string;
  from: number;
  to: number;
  active?: boolean;
}
export interface EditorProblem {
  line: number;
  severity: "error" | "warning";
  message: string;
}
/** A line whose numbers are tied to runs: `look` when one of them needs looking at. */
export interface EditorLineMark {
  line: number;
  look: boolean;
  title: string;
}
export interface Selection {
  from: number;
  to: number;
  text: string;
  fromLine: number;
  toLine: number;
}
export interface EditorHandle {
  /** Puts the cursor at the start of a line and shows it. */
  jump(line: number): void;
  /** Selects a range and shows it. */
  select(from: number, to: number): void;
  /** Where the cursor is. */
  cursor(): number;
  /** Replaces the text as typing would (it can be undone, and it is kept as a draft),
   *  changing only what differs, and puts the cursor at `cursor`. */
  edit(text: string, cursor?: number): void;
}

interface Props {
  /** A new key replaces the text with `value`; typing never does. */
  docKey: string;
  value: string;
  readOnly?: boolean;
  label: string;
  /** How the text is highlighted: LaTeX, or Markdown for Marp slides. */
  language?: "tex" | "markdown";
  problems: EditorProblem[];
  marks: EditorMark[];
  lineMarks?: EditorLineMark[];
  /** The insert-a-run's-number command. */
  onInsert?: () => void;
  onChange: (text: string) => void;
  onSave: () => void;
  onSelect: (selection: Selection | null) => void;
  onMark?: (id: string) => void;
  handle: React.MutableRefObject<EditorHandle | null>;
  className?: string;
}

type Modules = Awaited<ReturnType<typeof load>>;

async function load() {
  const [state, view, commands, search, language, stex, simple, lint, highlight] = await Promise.all([
    import("@codemirror/state"),
    import("@codemirror/view"),
    import("@codemirror/commands"),
    import("@codemirror/search"),
    import("@codemirror/language"),
    import("@codemirror/legacy-modes/mode/stex"),
    import("@codemirror/legacy-modes/mode/simple-mode"),
    import("@codemirror/lint"),
    import("@lezer/highlight"),
  ]);
  return { state, view, commands, search, language, stex, simple, lint, highlight };
}

/** Markdown as Marp reads it, from the modes already here: headings, rules (slide
 *  breaks), code, HTML comments (directives and run markers), links and emphasis. */
function markdown(m: Modules) {
  return m.simple.simpleMode({
    start: [
      { regex: /<!--/, token: "comment", push: "comment" },
      { regex: / {0,3}#{1,6}\s.*/, token: "header", sol: true },
      { regex: / {0,3}([-*_])( *\1){2,} *$/, token: "meta", sol: true },
      { regex: / {0,3}(`{3,}|~{3,}).*/, token: "meta", sol: true, push: "code" },
      { regex: /`[^`]*`/, token: "string" },
      { regex: /!?\[[^\]]*\]\([^)]*\)/, token: "link" },
      { regex: /(\*\*|__)(?=\S).*?\S\1/, token: "strong" },
      { regex: /(\*|_)(?=[^\s*_]).*?[^\s*_]\1/, token: "emphasis" },
      { regex: /\s*([-*+]|\d+[.)])\s/, token: "keyword", sol: true },
      { regex: /[^<`!\[*_]+/, token: null },
      { regex: /./, token: null },
    ],
    comment: [
      { regex: /.*?-->/, token: "comment", pop: true },
      { regex: /.*/, token: "comment" },
    ],
    code: [
      { regex: / {0,3}(`{3,}|~{3,})\s*$/, token: "meta", sol: true, pop: true },
      { regex: /.*/, token: "string" },
    ],
  });
}

/** Colours from the app's own tokens, so the editor follows light and dark. */
function theme(m: Modules) {
  const { tags: t } = m.highlight;
  const style = m.language.HighlightStyle.define([
    { tag: [t.keyword, t.tagName, t.function(t.variableName)], color: "var(--syntax-1)" },
    { tag: [t.bracket, t.paren, t.squareBracket], color: "var(--muted-foreground)" },
    { tag: [t.comment, t.lineComment], color: "var(--faint)", fontStyle: "italic" },
    { tag: [t.atom, t.number, t.string], color: "var(--syntax-2)" },
    { tag: [t.variableName, t.typeName], color: "var(--syntax-3)" },
    { tag: [t.heading, t.strong], fontWeight: "600" },
    { tag: [t.link, t.meta], color: "var(--syntax-1)" },
    { tag: t.emphasis, fontStyle: "italic" },
    { tag: t.invalid, color: "var(--destructive-foreground)" },
  ]);
  const look = m.view.EditorView.theme({
    "&": { height: "100%", backgroundColor: "var(--card)", color: "var(--foreground)", fontSize: "13px" },
    ".cm-scroller": { fontFamily: "var(--font-mono, ui-monospace, monospace)", lineHeight: "1.6" },
    ".cm-content": { caretColor: "var(--foreground)", padding: "8px 0" },
    ".cm-gutters": { backgroundColor: "var(--card)", color: "var(--faint)", borderRight: "1px solid var(--line-soft)" },
    ".cm-activeLine": { backgroundColor: "color-mix(in srgb, var(--accent) 60%, transparent)" },
    ".cm-activeLineGutter": { backgroundColor: "transparent", color: "var(--muted-foreground)" },
    "&.cm-focused .cm-selectionBackground, .cm-selectionBackground, ::selection": { backgroundColor: "var(--selection) !important" },
    "&.cm-focused": { outline: "none" },
    ".cm-cursor": { borderLeftColor: "var(--foreground)" },
    ".cm-searchMatch": { backgroundColor: "color-mix(in srgb, var(--amber) 30%, transparent)" },
    ".cm-searchMatch-selected": { backgroundColor: "color-mix(in srgb, var(--amber) 55%, transparent)" },
    ".cm-panels": { backgroundColor: "var(--raised)", color: "var(--foreground)", borderColor: "var(--border)" },
    ".cm-panel.cm-search": { padding: "6px 8px", fontSize: "12px" },
    ".cm-panel.cm-search input, .cm-panel.cm-search button": {
      fontSize: "12px",
      borderRadius: "6px",
      border: "1px solid var(--control-border)",
      background: "var(--control)",
      color: "var(--foreground)",
    },
    ".cm-paper-comment": { backgroundColor: "color-mix(in srgb, var(--amber) 22%, transparent)", borderBottom: "1px solid var(--amber)", cursor: "pointer" },
    ".cm-paper-comment-active": { backgroundColor: "color-mix(in srgb, var(--amber) 45%, transparent)" },
    ".cm-paper-number": { boxShadow: "inset 2px 0 0 var(--faint)" },
    ".cm-paper-number-look": { boxShadow: "inset 2px 0 0 var(--amber)", backgroundColor: "color-mix(in srgb, var(--amber) 7%, transparent)" },
    ".cm-lintRange-error": { backgroundImage: "none", textDecoration: "underline wavy var(--destructive-foreground)" },
    ".cm-lintRange-warning": { backgroundImage: "none", textDecoration: "underline wavy var(--amber)" },
    ".cm-tooltip": { backgroundColor: "var(--popover)", color: "var(--popover-foreground)", border: "1px solid var(--border)", borderRadius: "6px" },
    ".cm-diagnostic-error": { borderLeftColor: "var(--destructive-foreground)" },
    ".cm-diagnostic-warning": { borderLeftColor: "var(--amber)" },
  });
  return [look, m.language.syntaxHighlighting(style)];
}

export function PaperEditor(props: Props) {
  const host = useRef<HTMLDivElement>(null);
  const live = useRef(props);
  live.current = props;
  const ready = useRef<{
    m: Modules;
    view: InstanceType<Modules["view"]["EditorView"]>;
    set: (marks: EditorMark[]) => unknown;
    setLines: (marks: EditorLineMark[]) => unknown;
    readOnly: unknown;
  } | null>(null);
  const keyRef = useRef(props.docKey);

  // Made once; text, problems and marks arrive by effects below.
  useEffect(() => {
    let gone = false;
    let destroy = () => {};
    load().then((m) => {
      if (gone || !host.current) return;
      const { EditorState, StateEffect, StateField, Compartment } = m.state;
      const { EditorView, Decoration, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection } = m.view;
      const setMarks = StateEffect.define<EditorMark[]>();
      const markField = StateField.define({
        create: () => Decoration.none,
        update(set, tr) {
          let next = set.map(tr.changes);
          for (const effect of tr.effects) {
            if (!effect.is(setMarks)) continue;
            const length = tr.state.doc.length;
            const ranges = effect.value
              .filter((mark) => mark.from < mark.to && mark.to <= length)
              .sort((a, b) => a.from - b.from)
              .map((mark) => Decoration.mark({ class: cn("cm-paper-comment", mark.active && "cm-paper-comment-active"), attributes: { "data-comment": mark.id } }).range(mark.from, mark.to));
            next = Decoration.set(ranges, true);
          }
          return next;
        },
        provide: (field) => EditorView.decorations.from(field),
      });
      // Lines tied to runs, each marked as a whole.
      const setLines = StateEffect.define<EditorLineMark[]>();
      const lineField = StateField.define({
        create: () => Decoration.none,
        update(set, tr) {
          let next = set.map(tr.changes);
          for (const effect of tr.effects) {
            if (!effect.is(setLines)) continue;
            const doc = tr.state.doc;
            const ranges = effect.value
              .filter((mark) => mark.line >= 1 && mark.line <= doc.lines)
              .sort((a, b) => a.line - b.line)
              .map((mark) => Decoration.line({ class: cn("cm-paper-number", mark.look && "cm-paper-number-look"), attributes: { title: mark.title } }).range(doc.line(mark.line).from));
            next = Decoration.set(ranges, true);
          }
          return next;
        },
        provide: (field) => EditorView.decorations.from(field),
      });
      const readOnly = new Compartment();
      const state = EditorState.create({
        doc: live.current.value,
        extensions: [
          lineNumbers(),
          highlightActiveLineGutter(),
          highlightActiveLine(),
          drawSelection(),
          m.commands.history(),
          m.language.bracketMatching(),
          m.search.search({ top: true }),
          m.search.highlightSelectionMatches(),
          m.lint.lintGutter(),
          m.language.StreamLanguage.define(live.current.language === "markdown" ? markdown(m) : m.stex.stex),
          EditorView.lineWrapping,
          markField,
          lineField,
          readOnly.of(EditorState.readOnly.of(!!live.current.readOnly)),
          keymap.of([
            {
              key: "Mod-s",
              preventDefault: true,
              run: () => {
                live.current.onSave();
                return true;
              },
            },
            {
              key: "Mod-Alt-n",
              preventDefault: true,
              run: () => {
                if (!live.current.onInsert) return false;
                live.current.onInsert();
                return true;
              },
            },
            ...m.search.searchKeymap,
            ...m.commands.historyKeymap,
            ...m.commands.defaultKeymap,
          ]),
          EditorView.contentAttributes.of({ "aria-label": live.current.label }),
          EditorView.updateListener.of((update) => {
            if (update.docChanged && !update.transactions.some((t) => t.annotation(m.state.Transaction.remote))) {
              live.current.onChange(update.state.doc.toString());
            }
            if (update.selectionSet || update.docChanged) {
              const range = update.state.selection.main;
              if (range.empty) live.current.onSelect(null);
              else {
                const doc = update.state.doc;
                live.current.onSelect({
                  from: range.from,
                  to: range.to,
                  text: doc.sliceString(range.from, range.to),
                  fromLine: doc.lineAt(range.from).number,
                  toLine: doc.lineAt(range.to).number,
                });
              }
            }
          }),
          EditorView.domEventHandlers({
            click(event) {
              const mark = (event.target as HTMLElement).closest?.("[data-comment]");
              const id = mark?.getAttribute("data-comment");
              if (id) live.current.onMark?.(id);
              return false;
            },
          }),
          ...theme(m),
        ],
      });
      const view = new EditorView({ state, parent: host.current });
      ready.current = {
        m,
        view,
        set: (marks) => view.dispatch({ effects: setMarks.of(marks) }),
        setLines: (marks) => view.dispatch({ effects: setLines.of(marks) }),
        readOnly,
      };
      keyRef.current = live.current.docKey;
      live.current.handle.current = {
        jump(line) {
          const doc = view.state.doc;
          const at = doc.line(Math.min(Math.max(1, line), doc.lines)).from;
          view.dispatch({ selection: { anchor: at }, effects: EditorView.scrollIntoView(at, { y: "center" }) });
          view.focus();
        },
        select(from, to) {
          const length = view.state.doc.length;
          view.dispatch({ selection: { anchor: Math.min(from, length), head: Math.min(to, length) }, effects: EditorView.scrollIntoView(Math.min(from, length), { y: "center" }) });
        },
        cursor: () => view.state.selection.main.head,
        edit(text, cursor) {
          const old = view.state.doc.toString();
          let start = 0;
          while (start < old.length && start < text.length && old[start] === text[start]) start++;
          let end = 0;
          while (end < old.length - start && end < text.length - start && old[old.length - 1 - end] === text[text.length - 1 - end]) end++;
          const at = Math.min(cursor ?? start + (text.length - start - end), text.length);
          view.dispatch({
            changes: { from: start, to: old.length - end, insert: text.slice(start, text.length - end) },
            selection: { anchor: at },
            effects: EditorView.scrollIntoView(at, { y: "nearest" }),
            userEvent: "input",
          });
          view.focus();
        },
      };
      apply();
      destroy = () => view.destroy();
    });
    return () => {
      gone = true;
      destroy();
      ready.current = null;
      live.current.handle.current = null;
    };
  }, []);

  // A new file, or main's new text for a file with no draft, replaces the text.
  useEffect(() => {
    const r = ready.current;
    if (!r || keyRef.current === props.docKey) return;
    keyRef.current = props.docKey;
    r.view.dispatch({
      changes: { from: 0, to: r.view.state.doc.length, insert: props.value },
      selection: { anchor: 0 },
      annotations: r.m.state.Transaction.remote.of(true),
    });
  }, [props.docKey, props.value]);

  function apply() {
    const r = ready.current;
    if (!r) return;
    const { view, m } = r;
    const doc = view.state.doc;
    const diagnostics = live.current.problems
      .filter((p) => p.line >= 1 && p.line <= doc.lines)
      .map((p) => {
        const line = doc.line(p.line);
        return { from: line.from, to: Math.max(line.from, line.to), severity: p.severity, message: p.message };
      });
    view.dispatch(m.lint.setDiagnostics(view.state, diagnostics));
    r.set(live.current.marks);
    r.setLines(live.current.lineMarks || []);
    view.dispatch({ effects: (r.readOnly as InstanceType<Modules["state"]["Compartment"]>).reconfigure(m.state.EditorState.readOnly.of(!!live.current.readOnly)) });
  }

  useEffect(apply, [props.problems, props.marks, props.lineMarks, props.readOnly, props.docKey]);

  return <div ref={host} className={cn("h-full min-h-0 overflow-hidden", props.className)} data-testid="paper-editor" />;
}
