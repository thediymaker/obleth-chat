//! Reading what a TeX build printed for the problems a writer can act on: errors and
//! warnings with the file and line they came from. Tectonic prints them on its own
//! output as `error: main.tex:23: Undefined control sequence` and `warning: main.tex:57:
//! Overfull \vbox …`; LaTeX's own warnings (an undefined citation or reference) are only
//! in the TeX log, wrapped at 79 characters and naming the line but not the file;
//! BibTeX's are in its .blg file. latexmk with -file-line-error writes errors to the
//! log as `./main.tex:23: Undefined control sequence.`.

use serde::Serialize;

/// One problem a build reported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// The file as TeX named it, relative to the paper's folder; None when it did not
    /// say.
    pub file: Option<String>,
    pub line: Option<u32>,
    /// error or warning.
    pub severity: &'static str,
    pub message: String,
    /// The citation or label a warning is about, which finds its file when TeX did
    /// not name one.
    #[serde(skip)]
    pub key: Option<String>,
}

/// The most problems kept from one build.
pub const MAX_PROBLEMS: usize = 200;
const MAX_MESSAGE: usize = 300;
/// The width TeX wraps its log at.
const LOG_WIDTH: usize = 79;

/// `file:line: message`, when the text starts that way.
fn file_line(text: &str) -> Option<(&str, u32, &str)> {
    let mut from = 0;
    while let Some(at) = text[from..].find(':').map(|i| i + from) {
        let rest = &text[at + 1..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && rest[digits..].starts_with(':') {
            let file = text[..at].trim();
            if file.is_empty() || file.contains("://") {
                return None;
            }
            let message = rest[digits + 1..].trim();
            return Some((file, rest[..digits].parse().ok()?, message));
        }
        from = at + 1;
    }
    None
}

fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() > MAX_MESSAGE {
        format!("{}…", text.chars().take(MAX_MESSAGE).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn problem(
    file: Option<&str>,
    line: Option<u32>,
    severity: &'static str,
    message: &str,
) -> Problem {
    Problem {
        file: file.map(|f| f.trim_start_matches("./").to_owned()),
        line,
        severity,
        message: clip(message),
        key: None,
    }
}

/// Lines of Tectonic's own output that only say that something went wrong, which
/// the lines around them say better.
const GENERIC: [&str; 6] = [
    "something bad happened inside",
    "the XeTeX engine had an unrecoverable error",
    "warnings were issued by",
    "halted on potentially-recoverable error",
    "the TeX engine had an",
    "errors were issued by",
];

/// Problems in Tectonic's output.
fn from_output(stdout: &str, found: &mut Vec<Problem>) {
    for line in stdout.lines() {
        let (severity, rest) = if let Some(rest) = line.strip_prefix("error: ") {
            ("error", rest)
        } else if let Some(rest) = line.strip_prefix("warning: ") {
            ("warning", rest)
        } else {
            continue;
        };
        if let Some(path) = rest
            .strip_prefix("accessing absolute path `")
            .and_then(|r| r.split_once('`'))
            .map(|(path, _)| path)
        {
            found.push(problem(
                None,
                None,
                "warning",
                &format!("Reads a file outside the paper: {path}"),
            ));
            continue;
        }
        if let Some((file, number, message)) = file_line(rest) {
            // Font loading notes print as warnings with the font on lines of their own.
            if message.is_empty()
                || message.starts_with("Requested font")
                || message.starts_with("->")
            {
                continue;
            }
            found.push(problem(Some(file), Some(number), severity, message));
            continue;
        }
        if severity == "error" && !GENERIC.iter().any(|g| rest.contains(g)) {
            found.push(problem(None, None, "error", rest));
        }
    }
}

/// The source extensions an error line of the log may name.
fn is_source(file: &str) -> bool {
    [
        ".tex", ".sty", ".cls", ".bib", ".ltx", ".def", ".clo", ".cfg", ".bbl",
    ]
    .iter()
    .any(|e| file.ends_with(e))
}

/// Where a warning of the log starts: what it is from, and its text.
fn warning_start(line: &str) -> Option<(&str, &str)> {
    let at = line.find(" Warning: ")?;
    let from = &line[..at];
    let ok = from == "LaTeX"
        || from.starts_with("Package ") && from.split_whitespace().count() == 2
        || from.starts_with("Class ") && from.split_whitespace().count() == 2
        || from.starts_with("LaTeX ") && from.split_whitespace().count() == 2;
    ok.then(|| (from, &line[at + " Warning: ".len()..]))
}

/// Warnings that only say a rerun was needed, which Tectonic and latexmk do anyway,
/// or sum up others already listed.
const NOTES: [&str; 5] = [
    "There were undefined references",
    "There were undefined citations",
    "Label(s) may have changed",
    "Rerun to get",
    "Citation(s) may have changed",
];

/// The quoted name in a warning such as Citation `key' on page 1 undefined.
fn quoted(text: &str) -> Option<String> {
    let start = text.find('`')? + 1;
    let end = text[start..].find('\'')? + start;
    Some(text[start..end].to_owned())
}

/// Problems in the TeX log: file-line errors, and LaTeX's and packages' warnings.
fn from_log(log: &str, found: &mut Vec<Problem>) {
    let lines: Vec<&str> = log.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if let Some((file, number, message)) = file_line(line) {
            if is_source(file) && !message.is_empty() {
                found.push(problem(Some(file), Some(number), "error", message));
                i += 1;
                continue;
            }
        }
        let Some((from, body)) = warning_start(line) else {
            i += 1;
            continue;
        };
        // A warning runs on to the next blank line: lines TeX wrapped at its width
        // join as they were, and a package's own continuation lines start with its
        // name in brackets.
        let mut text = body.to_owned();
        let mut previous = line.chars().count();
        let mut j = i + 1;
        while j < lines.len() && !lines[j].trim().is_empty() {
            let next = lines[j];
            let trimmed = match next.trim_start().strip_prefix('(') {
                Some(rest) if rest.contains(')') => {
                    rest.split_once(')').map_or(next, |(_, r)| r).trim()
                }
                _ => next.trim(),
            };
            if previous >= LOG_WIDTH {
                text.push_str(next);
            } else {
                text.push(' ');
                text.push_str(trimmed);
            }
            previous = next.chars().count();
            j += 1;
        }
        i = j;
        let text = text.trim();
        if NOTES.iter().any(|n| text.starts_with(n)) {
            continue;
        }
        let (text, number) = match text.rfind(" on input line ") {
            Some(at) => {
                let digits: String = text[at + 15..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                (text[..at].trim_end_matches('.'), digits.parse().ok())
            }
            None => (text.trim_end_matches('.'), None),
        };
        let message = match from {
            "LaTeX" => text.to_owned(),
            other => format!(
                "{}: {text}",
                other.split_whitespace().last().unwrap_or(other)
            ),
        };
        let mut p = problem(None, number, "warning", &message);
        if text.starts_with("Citation")
            || text.starts_with("Reference")
            || text.starts_with("Label")
        {
            p.key = quoted(text);
        }
        found.push(p);
    }
}

/// Problems in BibTeX's .blg file.
fn from_blg(blg: &str, found: &mut Vec<Problem>) {
    let mut previous = "";
    for line in blg.lines() {
        if let Some(key) = line
            .strip_prefix("Warning--I didn't find a database entry for \"")
            .and_then(|r| r.strip_suffix('"'))
        {
            // LaTeX says the same of the citation, with its line.
            if !found.iter().any(|p| p.key.as_deref() == Some(key)) {
                let mut p = problem(
                    None,
                    None,
                    "warning",
                    &format!("No entry for {key} in the bibliography"),
                );
                p.key = Some(key.to_owned());
                found.push(p);
            }
        } else if let Some(rest) = line.strip_prefix("Warning--") {
            found.push(problem(None, None, "warning", rest));
        } else if let Some((message, place)) = line.split_once("---line ") {
            let mut parts = place.splitn(4, ' ');
            let number = parts.next().and_then(|n| n.parse().ok());
            let file = match (parts.next(), parts.next(), parts.next()) {
                (Some("of"), Some("file"), Some(file)) => Some(file.trim()),
                _ => None,
            };
            let message = if message.trim().is_empty() {
                previous
            } else {
                message
            };
            found.push(problem(file, number, "error", message));
        } else if let Some(file) = line.strip_prefix("I couldn't open database file ") {
            found.push(problem(
                None,
                None,
                "error",
                &format!("BibTeX could not open {}", file.trim()),
            ));
        }
        previous = line;
    }
}

/// The problems of one build, errors first, each once.
pub fn parse(stdout: &str, log: &str, blg: &str) -> Vec<Problem> {
    let mut found = Vec::new();
    from_output(stdout, &mut found);
    from_log(log, &mut found);
    from_blg(blg, &mut found);
    let mut seen = std::collections::HashSet::new();
    found.retain(|p| seen.insert((p.file.clone(), p.line, p.message.clone())));
    found.sort_by_key(|p| p.severity != "error");
    found.truncate(MAX_PROBLEMS);
    found
}

/// Gives problems without a file the file they are about: a citation or label is
/// looked for on its line in each of `sources` (path, text), then anywhere; anything
/// else with a line is put in `main`.
pub fn place(problems: &mut [Problem], sources: &[(String, String)], main: &str) {
    for p in problems.iter_mut().filter(|p| p.file.is_none()) {
        if let Some(key) = p.key.clone() {
            let on_line = |text: &str, n: u32| {
                text.lines()
                    .nth(n.saturating_sub(1) as usize)
                    .is_some_and(|l| l.contains(&key))
            };
            let found = p
                .line
                .and_then(|n| sources.iter().find(|(_, text)| on_line(text, n)))
                .map(|(path, _)| (path.clone(), p.line))
                .or_else(|| {
                    sources.iter().find_map(|(path, text)| {
                        let at = text.lines().position(|l| l.contains(&key))?;
                        Some((path.clone(), Some(at as u32 + 1)))
                    })
                });
            if let Some((path, line)) = found {
                p.file = Some(path);
                p.line = line;
                continue;
            }
        }
        if p.line.is_some() {
            p.file = Some(main.to_owned());
        }
    }
}

/// The pages TeX wrote, from the log's last line about its output.
pub fn pages(log: &str) -> Option<i32> {
    let at = log.rfind("Output written on ")?;
    let rest = &log[at..];
    let open = rest.find('(')? + 1;
    let digits: String = rest[open..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACM_OUT: &str = include_str!("testdata/acm.stdout");
    const ACM_LOG: &str = include_str!("testdata/acm.log");
    const ERROR_OUT: &str = include_str!("testdata/error.stdout");
    const ERROR_LOG: &str = include_str!("testdata/error.log");
    const CITE_OUT: &str = include_str!("testdata/citation.stdout");
    const CITE_LOG: &str = include_str!("testdata/citation.log");
    const CITE_BLG: &str = include_str!("testdata/citation.blg");
    const OUTSIDE_OUT: &str = include_str!("testdata/outside.stdout");

    #[test]
    fn an_error_is_read_with_its_file_and_line() {
        let found = parse(ERROR_OUT, ERROR_LOG, "");
        assert_eq!(found[0].severity, "error");
        assert_eq!(found[0].file.as_deref(), Some("main.tex"));
        assert_eq!(found[0].line, Some(23));
        assert_eq!(found[0].message, "Undefined control sequence");
        // Tectonic's own lines about the engine stopping are not problems of their own.
        assert!(
            !found.iter().any(|p| p.message.contains("XeTeX")),
            "{found:?}"
        );
        // The build stopped at the error, before any page was written.
        assert_eq!(pages(ERROR_LOG), None);
    }

    #[test]
    fn undefined_citations_and_references_come_from_the_log_with_their_line() {
        let found = parse(CITE_OUT, CITE_LOG, CITE_BLG);
        let citation = found
            .iter()
            .find(|p| p.message.starts_with("Citation"))
            .unwrap();
        assert_eq!(
            citation.message,
            "Citation `nobody2020' on page 1 undefined"
        );
        assert_eq!(citation.line, Some(23));
        assert_eq!(citation.key.as_deref(), Some("nobody2020"));
        assert!(
            found
                .iter()
                .any(|p| p.message == "Reference `fig:none' on page 1 undefined"
                    && p.line == Some(23))
        );
        // BibTeX's missing entry is the same citation, said once.
        assert!(
            !found.iter().any(|p| p.message.starts_with("No entry")),
            "{found:?}"
        );
        // The summary at the end is not a problem of its own.
        assert!(!found.iter().any(|p| p.message.contains("There were")));
        assert_eq!(pages(CITE_LOG), Some(1));

        let mut found = found;
        let sources = vec![
            (
                "paper/main.tex".to_owned(),
                include_str!("skeletons/article/main.tex").replace(
                    "Describe what was run",
                    "Describe~\\cite{nobody2020} and \\ref{fig:none} what was run",
                ),
            ),
            ("paper/refs.bib".to_owned(), String::new()),
        ];
        place(&mut found, &sources, "paper/main.tex");
        assert!(
            found
                .iter()
                .all(|p| p.file.as_deref() == Some("paper/main.tex")),
            "{found:?}"
        );
    }

    #[test]
    fn a_wrapped_warning_is_joined_where_tex_broke_it() {
        let found = parse("", ERROR_LOG, "");
        let wrapped = found
            .iter()
            .find(|p| p.message.contains("lamport1994latex"))
            .unwrap();
        assert_eq!(wrapped.line, Some(20));
        assert_eq!(
            wrapped.message,
            "Citation `lamport1994latex' on page 1 undefined"
        );
        // Asking for a rerun is not a problem: Tectonic and latexmk rerun anyway.
        assert!(
            !found.iter().any(|p| p.message.contains("Rerun")),
            "{found:?}"
        );
        // A package's warning names the package, and its own continuation lines join.
        let log = "Package natbib Warning: Citation `smith' on page 2 undefined on input line 5\n(natbib)                in the bibliography.\n\n";
        let found = parse("", log, "");
        assert_eq!(
            found[0].message,
            "natbib: Citation `smith' on page 2 undefined"
        );
        assert_eq!(
            (found[0].line, found[0].key.as_deref()),
            (Some(5), Some("smith"))
        );
    }

    #[test]
    fn font_loading_notes_are_left_out_and_box_warnings_kept() {
        let found = parse(ACM_OUT, ACM_LOG, "");
        assert!(
            !found.iter().any(|p| p.message.contains("Requested font")),
            "{found:?}"
        );
        assert!(!found.iter().any(|p| p.message.contains("->")));
        let boxed = found
            .iter()
            .find(|p| p.message.starts_with("Overfull \\vbox"))
            .unwrap();
        assert_eq!(
            (boxed.file.as_deref(), boxed.line),
            (Some("main.tex"), Some(57))
        );
        assert!(found.iter().all(|p| p.severity == "warning"));
        assert_eq!(pages(ACM_LOG), Some(1));
    }

    #[test]
    fn reading_files_outside_the_paper_is_shown() {
        let found = parse(OUTSIDE_OUT, "", "");
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[1].message,
            "Reads a file outside the paper: /etc/passwd"
        );
    }

    #[test]
    fn latexmk_errors_and_bibtex_syntax_errors_name_their_file() {
        let log = "(./main.tex\n./main.tex:12: Undefined control sequence.\nl.12 \\foo\n";
        let found = parse(
            "",
            log,
            "I was expecting a `,' or a `}'---line 5 of file refs.bib\n",
        );
        assert_eq!(
            found[0],
            problem(
                Some("main.tex"),
                Some(12),
                "error",
                "Undefined control sequence."
            )
        );
        assert_eq!(found[1].file.as_deref(), Some("refs.bib"));
        assert_eq!(found[1].line, Some(5));
    }
}
