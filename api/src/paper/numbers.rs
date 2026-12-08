//! Numbers in a paper or a deck that came from a research run, kept tied to the run.
//! A line that holds such a number ends with a marker naming the run and the value it
//! printed: a LaTeX comment `% run 3: tokens_per_s`, or in Markdown an HTML comment
//! `<!-- run 3: tokens_per_s -->`. Without a name (`% run 3`) it is the research's
//! main metric; several markers may end one line, separated by `;`.
//!
//! Each marker is checked in code, never by a model: the line must hold what the run
//! printed under that name as a number, compared within rounding to the digits
//! written, read and compared as the report check reads a reply (`research::report`).
//! A marker that names no run, no value the run printed, or a run that did not finish
//! is reported as such, and a newer completed run of the same experiment is named
//! with what it printed. The check reads the paper's files on main with the person's
//! drafts laid over them, so it follows them as they type.

use super::{paper_of, Paper};
use crate::code::{repo, write};
use crate::research::{
    self,
    report::{self, Facts, Found},
};
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Files read for markers, and markers checked, in one paper.
const MAX_FILES: usize = 100;
const MAX_MARKERS: usize = 500;
/// The longest value name a marker may give, as research metrics are named.
const MAX_NAME: usize = 64;
/// Main's texts kept between calls, for this many papers.
const KEPT: usize = 16;
/// Runs offered for inserting a number.
const MAX_RUNS: usize = 200;

/// How a file writes comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// `% run 3: name`
    Latex,
    /// `<!-- run 3: name -->`
    Markdown,
}

impl Style {
    pub fn of(path: &str) -> Option<Self> {
        match write::extension(path).as_str() {
            "tex" => Some(Self::Latex),
            "md" | "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }
}

/// One marker at the end of a line: the run, the value's name as written (None for the
/// research's main metric), and where the run's number is in the line, in characters.
#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub run: i32,
    pub name: Option<String>,
    pub run_from: usize,
    pub run_to: usize,
    /// The marker as written, trimmed.
    pub text: String,
}

/// A line with markers: where its own text ends (the comment's start), in characters,
/// and its markers in order.
#[derive(Clone, Debug, PartialEq)]
pub struct Marked {
    pub content_end: usize,
    pub markers: Vec<Marker>,
}

/// Reads `run 3`, `run #3`, `run 3: tokens_per_s` with any spacing and case, starting
/// at character `base` of the line. None unless the whole text is one marker.
fn marker(chars: &[char], base: usize) -> Option<Marker> {
    let mut i = 0;
    let skip = |i: &mut usize| {
        while chars.get(*i).is_some_and(|c| c.is_whitespace()) {
            *i += 1;
        }
    };
    skip(&mut i);
    let start = i;
    let word: String = chars.get(i..i + 3)?.iter().collect();
    if !word.eq_ignore_ascii_case("run") {
        return None;
    }
    i += 3;
    skip(&mut i);
    if chars.get(i) == Some(&'#') {
        i += 1;
        skip(&mut i);
    }
    let run_from = i;
    while chars.get(i).is_some_and(char::is_ascii_digit) {
        i += 1;
    }
    if i == run_from || i - run_from > 9 {
        return None;
    }
    let run: i32 = chars[run_from..i].iter().collect::<String>().parse().ok()?;
    let run_to = i;
    skip(&mut i);
    let mut name = None;
    if chars.get(i) == Some(&':') {
        i += 1;
        skip(&mut i);
        let from = i;
        if !chars
            .get(i)
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
        {
            return None;
        }
        while chars
            .get(i)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
        {
            i += 1;
        }
        if i - from > MAX_NAME {
            return None;
        }
        name = Some(chars[from..i].iter().collect::<String>());
        skip(&mut i);
    }
    if i != chars.len() {
        return None;
    }
    let end = chars[..i]
        .iter()
        .rposition(|c| !c.is_whitespace())
        .map_or(i, |k| k + 1);
    Some(Marker {
        run,
        name,
        run_from: base + run_from,
        run_to: base + run_to,
        text: chars[start..end].iter().collect(),
    })
}

/// Markers separated by `;`, from character `base` of the line. None unless every part
/// is a marker.
fn marker_list(chars: &[char], base: usize) -> Option<Vec<Marker>> {
    let mut out = Vec::new();
    let mut from = 0;
    for (k, c) in chars.iter().enumerate().chain([(chars.len(), &';')]) {
        if *c == ';' {
            out.push(marker(&chars[from..k], base + from)?);
            from = k + 1;
        }
    }
    Some(out)
}

/// Where a LaTeX line's comment starts: the first % not escaped by a backslash.
fn latex_comment(chars: &[char]) -> Option<usize> {
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '%' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// The markers that end a line, if any.
pub fn read_markers(line: &str, style: Style) -> Option<Marked> {
    let chars: Vec<char> = line.chars().collect();
    match style {
        Style::Latex => {
            let at = latex_comment(&chars)?;
            let mut from = at;
            while chars.get(from) == Some(&'%') {
                from += 1;
            }
            let markers = marker_list(&chars[from..], from)?;
            Some(Marked {
                content_end: at,
                markers,
            })
        }
        Style::Markdown => {
            // Comments at the end of the line, read from the last one back.
            let mut end = chars.len();
            let mut found: Vec<Vec<Marker>> = Vec::new();
            loop {
                while end > 0 && chars[end - 1].is_whitespace() {
                    end -= 1;
                }
                if end < 7 || chars[end - 3..end] != ['-', '-', '>'] {
                    break;
                }
                let Some(open) = (0..end - 3)
                    .rev()
                    .find(|&k| chars.get(k..k + 4) == Some(&['<', '!', '-', '-']))
                else {
                    break;
                };
                if open + 4 > end - 3 {
                    break;
                }
                let Some(list) = marker_list(&chars[open + 4..end - 3], open + 4) else {
                    break;
                };
                found.push(list);
                end = open;
            }
            if found.is_empty() {
                return None;
            }
            Some(Marked {
                content_end: end,
                markers: found.into_iter().rev().flatten().collect(),
            })
        }
    }
}

/// Commands whose braces hold no prose: their numbers are not the paper's numbers.
const NOT_PROSE: [&str; 27] = [
    "label",
    "ref",
    "eqref",
    "autoref",
    "cref",
    "Cref",
    "pageref",
    "cite",
    "citep",
    "citet",
    "url",
    "href",
    "includegraphics",
    "input",
    "include",
    "hspace",
    "vspace",
    "column",
    "begin",
    "end",
    "resizebox",
    "scalebox",
    "setlength",
    "rule",
    "vskip",
    "hskip",
    "frame",
];

/// The line's own text with what is not prose blanked out, character for character, so
/// places stay where they are: LaTeX commands' options and the braces of commands that
/// name labels, files and lengths; Markdown images and link targets.
fn prose(content: &[char], style: Style) -> Vec<char> {
    let mut out = content.to_vec();
    let blank = |out: &mut Vec<char>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            *c = ' ';
        }
    };
    // The end of a bracketed group opened at `at`, nesting counted.
    let close = |at: usize, open: char, shut: char| -> Option<usize> {
        let mut depth = 0;
        let mut k = at;
        while k < content.len() {
            if content[k] == '\\' {
                k += 2;
                continue;
            }
            if content[k] == open {
                depth += 1;
            } else if content[k] == shut {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            k += 1;
        }
        None
    };
    match style {
        Style::Latex => {
            let mut i = 0;
            while i < content.len() {
                if content[i] != '\\' {
                    i += 1;
                    continue;
                }
                let start = i + 1;
                let mut k = start;
                while content.get(k).is_some_and(char::is_ascii_alphabetic) {
                    k += 1;
                }
                if k == start {
                    i += 2;
                    continue;
                }
                let name: String = content[start..k].iter().collect();
                let not_prose = NOT_PROSE.contains(&name.as_str());
                loop {
                    let mut j = k;
                    while content.get(j) == Some(&' ') {
                        j += 1;
                    }
                    match content.get(j) {
                        Some('[') => match close(j, '[', ']') {
                            Some(end) => {
                                blank(&mut out, j, end);
                                k = end;
                            }
                            None => break,
                        },
                        Some('{') if not_prose => match close(j, '{', '}') {
                            Some(end) => {
                                blank(&mut out, j, end);
                                k = end;
                            }
                            None => break,
                        },
                        _ => break,
                    }
                }
                i = k;
            }
            // A length such as 0.5\textwidth is no number of the paper's.
            for unit in [
                "\\textwidth",
                "\\linewidth",
                "\\textheight",
                "\\columnwidth",
            ] {
                let u: Vec<char> = unit.chars().collect();
                let mut k = 0;
                while k + u.len() <= content.len() {
                    if content[k..k + u.len()] == u[..] {
                        let mut from = k;
                        while from > 0
                            && (content[from - 1].is_ascii_digit() || content[from - 1] == '.')
                        {
                            from -= 1;
                        }
                        blank(&mut out, from, k);
                    }
                    k += 1;
                }
            }
        }
        Style::Markdown => {
            let mut i = 0;
            while i < content.len() {
                match content[i] {
                    // An image, whole: its size (w:300) and its path.
                    '!' if content.get(i + 1) == Some(&'[') => {
                        if let Some(alt_end) = close(i + 1, '[', ']') {
                            let end = if content.get(alt_end) == Some(&'(') {
                                close(alt_end, '(', ')').unwrap_or(alt_end)
                            } else {
                                alt_end
                            };
                            blank(&mut out, i, end);
                            i = end;
                            continue;
                        }
                        i += 1;
                    }
                    // A link's target; its words stay.
                    ']' if content.get(i + 1) == Some(&'(') => {
                        let end = close(i + 1, '(', ')').unwrap_or(i + 1);
                        blank(&mut out, i + 1, end);
                        i = end.max(i + 1);
                    }
                    _ => i += 1,
                }
            }
        }
    }
    out
}

/// What a marker came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The line holds the run's value.
    Matches,
    /// No number on the line is the run's value.
    Differs,
    /// The research has no run of that number.
    NoRun,
    /// The run printed no value of that name.
    NoValue,
    /// The run is running, failed, was stopped or was lost.
    Unfinished,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matches => "matches",
            Self::Differs => "differs",
            Self::NoRun => "no-run",
            Self::NoValue => "no-value",
            Self::Unfinished => "unfinished",
        }
    }
}

/// A number of the line that stands for a value: which, scaled by 100 when it is a
/// percentage of a fraction the run printed, and its relative difference.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick {
    pub index: usize,
    pub scale: f64,
    pub relative: f64,
}

/// One marker checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub marker: Marker,
    pub outcome: Outcome,
    /// The value's name as the runs print it, in lower case.
    pub name: String,
    /// What the run printed under it.
    pub printed: Option<f64>,
    /// The run's status, when there is such a run.
    pub status: Option<String>,
    /// The number that matches, or the nearest one when none does.
    pub number: Option<Pick>,
    /// A newer completed run of the same experiment that printed the value: its number
    /// and value, and the number of the line it would replace.
    pub newer: Option<(i32, f64, Option<Pick>)>,
}

/// How far `n` is from `value`, as a share of the value; a percentage may stand for a
/// fraction (93.1% for 0.931).
fn distance(n: &Found, value: f64) -> (f64, f64) {
    let rel = |scale: f64| {
        let target = value * scale;
        (n.number.value - target).abs() / target.abs().max(1e-12)
    };
    if n.number.percent && rel(100.0) < rel(1.0) {
        (rel(100.0), 100.0)
    } else {
        (rel(1.0), 1.0)
    }
}

/// The number of `numbers` that matches `value`, or the nearest of those not `taken`.
fn pick(numbers: &[Found], value: f64, taken: &[usize]) -> (Option<Pick>, bool) {
    if let Some(index) = numbers.iter().position(|n| n.number.matches(value)) {
        let (relative, scale) = distance(&numbers[index], value);
        return (
            Some(Pick {
                index,
                scale,
                relative,
            }),
            true,
        );
    }
    let nearest = numbers
        .iter()
        .enumerate()
        .filter(|(k, _)| !taken.contains(k))
        .map(|(index, n)| {
            let (relative, scale) = distance(n, value);
            Pick {
                index,
                scale,
                relative,
            }
        })
        .min_by(|a, b| a.relative.total_cmp(&b.relative));
    (nearest, false)
}

/// The newest completed run of the same experiment as `run`, after it, that printed
/// `name`.
fn newer(runs: &BTreeMap<i32, Facts>, run: i32, name: &str) -> Option<(i32, f64)> {
    let experiment = runs.get(&run)?.experiment?;
    runs.range(run + 1..)
        .rev()
        .find(|(_, f)| {
            f.experiment == Some(experiment)
                && f.status == "completed"
                && f.values.contains_key(name)
        })
        .map(|(n, f)| (*n, f.values[name]))
}

/// The numbers a line's own text holds, without a run's own number ("run 3").
pub fn line_numbers(content: &[char], style: Style) -> Vec<Found> {
    let text: String = prose(content, style).into_iter().collect();
    report::numbers(&text)
        .into_iter()
        .filter(|n| !matches!(n.word_before.as_deref(), Some("run" | "runs")))
        .collect()
}

/// Checks each marker of a line against the runs. `metric` is the research's main
/// metric in lower case.
pub fn check_line(
    numbers: &[Found],
    markers: &[Marker],
    runs: &BTreeMap<i32, Facts>,
    metric: &str,
) -> Vec<Checked> {
    let mut out: Vec<Checked> = markers
        .iter()
        .map(|m| {
            let name = m
                .name
                .as_deref()
                .map_or_else(|| metric.to_owned(), str::to_lowercase);
            let facts = runs.get(&m.run);
            let printed = facts.and_then(|f| f.values.get(&name).copied());
            let outcome = match facts {
                None => Outcome::NoRun,
                Some(f) if f.status != "completed" => Outcome::Unfinished,
                Some(_) if printed.is_none() => Outcome::NoValue,
                Some(_) => Outcome::Differs,
            };
            Checked {
                marker: m.clone(),
                outcome,
                printed,
                status: facts.map(|f| f.status.clone()),
                number: None,
                newer: newer(runs, m.run, &name).map(|(n, v)| (n, v, None)),
                name,
            }
        })
        .collect();
    // First the values the line holds, so a number one marker matches is not offered
    // to another as the one to replace.
    let mut taken = Vec::new();
    for c in &mut out {
        if let (Outcome::Differs, Some(value)) = (c.outcome, c.printed) {
            if let (Some(found), true) = pick(numbers, value, &[]) {
                taken.push(found.index);
                c.outcome = Outcome::Matches;
                c.number = Some(found);
            }
        }
    }
    for c in &mut out {
        if c.outcome == Outcome::Differs {
            c.number = c.printed.and_then(|v| pick(numbers, v, &taken).0);
        }
        let current = c.number.clone();
        if let Some((_, value, place)) = &mut c.newer {
            *place = current.or_else(|| pick(numbers, *value, &taken).0);
        }
    }
    out
}

/// A number as LaTeX writes it, as a reader sees it: `4{,}920` and `4\,920` as 4,920,
/// `93.4\%` as 93.4%.
fn readable(text: &str) -> String {
    text.replace("{,}", ",")
        .replace("\\,", ",")
        .replace("\\%", "%")
}

/// `value` written as `written` is: the same number of decimals, the same thousands
/// separator (`,`, LaTeX's `{,}` or `\,`), an exponent when it had one, and its minus
/// sign. `written` is the number without a percent sign.
pub fn format_like(written: &str, value: f64) -> String {
    let minus = if written.starts_with('−') {
        "−"
    } else {
        "-"
    };
    let body = written.trim_start_matches(['-', '−']);
    let (mantissa, exponent) = match body.find(['e', 'E']) {
        Some(at) => (&body[..at], Some(&body[at..at + 1])),
        None => (body, None),
    };
    let decimals = mantissa.split_once('.').map_or(0, |(_, d)| d.len());
    let separator = ["{,}", "\\,", ","]
        .into_iter()
        .find(|s| mantissa.contains(s))
        .unwrap_or("");
    let mut out = match exponent {
        Some(e) => {
            let s = format!("{:.*e}", decimals, value.abs());
            let (m, power) = s.split_once('e').unwrap_or((&s, "0"));
            format!("{m}{e}{power}")
        }
        None => {
            let s = format!("{:.*}", decimals, value.abs());
            let (int, frac) = match s.split_once('.') {
                Some((i, f)) => (i.to_owned(), Some(f.to_owned())),
                None => (s.clone(), None),
            };
            let mut grouped = String::new();
            for (k, c) in int.chars().enumerate() {
                if k > 0 && (int.len() - k) % 3 == 0 && !separator.is_empty() {
                    grouped.push_str(separator);
                }
                grouped.push(c);
            }
            match frac {
                Some(f) => format!("{grouped}.{f}"),
                None => grouped,
            }
        }
    };
    if value < 0.0 && out.chars().any(|c| c.is_ascii_digit() && c != '0') {
        out.insert_str(0, minus);
    }
    out
}

/// Character offsets of a line as JavaScript counts them (UTF-16 code units).
fn utf16(line: &str) -> Vec<usize> {
    let mut at = vec![0];
    let mut n = 0;
    for c in line.chars() {
        n += c.len_utf16();
        at.push(n);
    }
    at
}

/// The sentence of a line that holds character `at`, or the line, shortened.
fn sentence(content: &str, at: Option<usize>) -> String {
    let text = content.trim();
    let table = text.contains('&') || text.starts_with('|');
    if let (Some(at), false) = (at, table) {
        let mut seen = 0;
        let offset = content.chars().count() - content.trim_start().chars().count();
        for s in report::sentences(text) {
            let len = s.chars().count();
            if at >= offset + seen && at < offset + seen + len {
                return report::shorten(s);
            }
            // The space after a sentence end belongs to neither.
            seen += len;
            while text.chars().nth(seen).is_some_and(char::is_whitespace) {
                seen += 1;
            }
        }
    }
    report::shorten(text.trim_end_matches(['\\', ' ']))
}

/// A replacement in a line: from and to in UTF-16 code units, and the text.
fn replace(units: &[usize], from: usize, to: usize, text: String) -> Value {
    json!({"from": units[from], "to": units[to], "text": text})
}

/// One checked marker as the Paper tab shows it.
fn item(
    path: &str,
    line_no: usize,
    line: &str,
    content: &[char],
    numbers: &[Found],
    c: &Checked,
) -> Value {
    let units = utf16(line);
    let content_text: String = content.iter().collect();
    let number = c.number.as_ref().map(|p| &numbers[p.index]);
    let value_shown = |p: &Pick, v: f64, n: &Found| format_like(n.number.digits(), v * p.scale);
    let fix = match (c.outcome, &c.number, c.printed) {
        (Outcome::Differs, Some(p), Some(v)) => {
            let n = &numbers[p.index];
            let text = value_shown(p, v, n);
            Some(
                json!({"label": format!("Use {}", readable(&text)), "edits": [replace(&units, n.start, n.end, text)]}),
            )
        }
        _ => None,
    };
    let newer = c.newer.as_ref().map(|(run, value, place)| {
        let mut edits = vec![replace(
            &units,
            c.marker.run_from,
            c.marker.run_to,
            run.to_string(),
        )];
        if let Some(p) = place {
            let n = &numbers[p.index];
            edits.push(replace(&units, n.start, n.end, value_shown(p, *value, n)));
        }
        edits.sort_by_key(|e| std::cmp::Reverse(e["from"].as_u64()));
        json!({
            "run": run,
            "printed": report::shown(*value),
            "fix": {"label": format!("Use run {run}"), "edits": edits},
        })
    });
    json!({
        "path": path,
        "line": line_no,
        "lineText": line,
        "sentence": sentence(&content_text, number.map(|n| n.start)),
        "marker": {"text": c.marker.text, "run": c.marker.run, "name": c.marker.name},
        "outcome": c.outcome.as_str(),
        "name": c.name,
        "printed": c.printed.map(report::shown),
        "status": c.status,
        "number": number.map(|n| json!({
            "written": n.number.written,
            "relative": c.number.as_ref().map(|p| p.relative),
        })),
        "fix": fix,
        "newer": newer,
    })
}

/// Every marker in `texts` (path, text), checked.
pub fn check_texts(
    texts: &[(String, String)],
    runs: &BTreeMap<i32, Facts>,
    metric: &str,
) -> Vec<Value> {
    let mut items = Vec::new();
    for (path, text) in texts {
        let Some(style) = Style::of(path) else {
            continue;
        };
        let mut fenced = false;
        for (k, line) in text.lines().enumerate() {
            // Markdown's code blocks hold code, not the deck's numbers.
            if style == Style::Markdown && line.trim_start().starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if fenced {
                continue;
            }
            let Some(marked) = read_markers(line, style) else {
                continue;
            };
            let chars: Vec<char> = line.chars().collect();
            let content = &chars[..marked.content_end];
            let numbers = line_numbers(content, style);
            for c in check_line(&numbers, &marked.markers, runs, metric) {
                if items.len() >= MAX_MARKERS {
                    return items;
                }
                items.push(item(path, k + 1, line, content, &numbers, &c));
            }
        }
    }
    items
}

/// The counts the status strip shows.
fn counts(items: &[Value]) -> Value {
    let count = |outcome: &str| items.iter().filter(|i| i["outcome"] == outcome).count();
    json!({
        "total": items.len(),
        "matches": count("matches"),
        "differs": count("differs"),
        "noRun": count("no-run"),
        "noValue": count("no-value"),
        "unfinished": count("unfinished"),
        "newer": items.iter().filter(|i| !i["newer"].is_null()).count(),
    })
}

type Texts = Arc<Vec<(String, String)>>;

/// A project, a commit of its main and a paper's folder.
type TextsKey = (Uuid, String, String);

/// The texts of main read last, by project, main and folder: reading main means
/// loading the project's code, and main changes far less often than drafts.
static MAIN_TEXTS: Mutex<Vec<(TextsKey, Texts)>> = Mutex::new(Vec::new());

/// The .tex and .md files of the paper's folder on `main`.
async fn main_texts(pool: &PgPool, paper: &Paper, main: &str) -> Result<Texts, ApiError> {
    let key = (paper.project_id, main.to_owned(), paper.folder.clone());
    if let Some((_, texts)) = MAIN_TEXTS
        .lock()
        .expect("texts")
        .iter()
        .find(|(k, _)| *k == key)
    {
        return Ok(texts.clone());
    }
    let mut db = pool.acquire().await?;
    let server = repo::Repo::load(&mut db, paper.project_id).await?;
    drop(db);
    let mut texts = Vec::new();
    if server.main.as_deref() == Some(main) {
        for entry in server
            .files_under(main, &paper.folder)
            .await?
            .into_iter()
            .filter(|e| e.is_file() && Style::of(&e.path).is_some())
            .filter(|e| e.size.unwrap_or(0) <= write::MAX_TEXT as i64)
            .take(MAX_FILES)
        {
            let out = server
                .git(&["cat-file", "blob", &entry.sha])
                .await?
                .check("read")?;
            if !out.stdout.contains(&0) {
                if let Ok(text) = String::from_utf8(out.stdout) {
                    texts.push((entry.path, text));
                }
            }
        }
    }
    let texts = Arc::new(texts);
    let mut kept = MAIN_TEXTS.lock().expect("texts");
    kept.retain(|(k, _)| *k != key);
    kept.push((key, texts.clone()));
    if kept.len() > KEPT {
        kept.remove(0);
    }
    Ok(texts)
}

/// The paper's .tex and .md files on main with person `owner`'s drafts over them.
pub async fn texts(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
) -> Result<Vec<(String, String)>, ApiError> {
    let main = repo::head(&mut *pool.acquire().await?, paper.project_id)
        .await?
        .map(|(sha, _)| sha);
    let mut texts: BTreeMap<String, String> = match &main {
        Some(main) => main_texts(pool, paper, main)
            .await?
            .iter()
            .cloned()
            .collect(),
        None => BTreeMap::new(),
    };
    let drafts: Vec<(String, String)> = sqlx::query_as(
        "SELECT path, content FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2",
    )
    .bind(paper.id)
    .bind(owner)
    .fetch_all(pool)
    .await?;
    for (path, content) in drafts {
        if Style::of(&path).is_some() && write::within(&paper.folder, &path).is_ok() {
            texts.insert(path, content);
        }
    }
    Ok(texts.into_iter().take(MAX_FILES).collect())
}

/// What the numbers route answers for person `owner`.
pub async fn numbers(pool: &PgPool, paper: &Paper, owner: Uuid) -> Result<Value, ApiError> {
    let Some(research) = research::for_project(pool, paper.project_id).await? else {
        return Ok(json!({"available": false}));
    };
    let (runs, metric, _) = report::facts(pool, &research)
        .await
        .ok_or_else(ApiError::internal)?;
    let texts = texts(pool, paper, owner).await?;
    let items = check_texts(&texts, &runs, &metric);
    let offered: Vec<Value> = runs
        .iter()
        .rev()
        .take(MAX_RUNS)
        .map(|(n, f)| {
            json!({
                "number": n,
                "title": f.title,
                "status": f.status,
                "values": f.values.iter().map(|(k, v)| json!({"name": k, "value": report::shown(*v)})).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({
        "available": true,
        "metric": metric,
        "counts": counts(&items),
        "items": items,
        "runs": offered,
    }))
}

/// GET …/numbers: the paper's markers checked against the project's research runs,
/// over main with the caller's drafts, for people who may see the project.
pub async fn route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    Ok(Json(numbers(pool, &paper, user.id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(experiment: u128, status: &str, values: &[(&str, f64)]) -> Facts {
        Facts {
            title: "idea".into(),
            parent: None,
            status: status.into(),
            values: values.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            experiment: Some(Uuid::from_u128(experiment)),
        }
    }

    /// Run 3 and run 7 ran one experiment; run 5 another; run 4 failed; run 6 runs.
    fn runs() -> BTreeMap<i32, Facts> {
        BTreeMap::from([
            (
                3,
                run(
                    1,
                    "completed",
                    &[
                        ("tokens_per_s", 4920.4),
                        ("p50_ms", 12.14),
                        ("loss", 2.3148),
                    ],
                ),
            ),
            (4, run(2, "failed", &[("tokens_per_s", 10.0)])),
            (
                5,
                run(
                    2,
                    "completed",
                    &[("tokens_per_s", 5110.0), ("hit_rate", 0.931)],
                ),
            ),
            (6, run(3, "running", &[])),
            (
                7,
                run(1, "completed", &[("tokens_per_s", 5012.0), ("loss", 2.2)]),
            ),
        ])
    }

    fn checked(line: &str, style: Style) -> Vec<Checked> {
        let marked = read_markers(line, style).expect("markers");
        let chars: Vec<char> = line.chars().collect();
        let numbers = line_numbers(&chars[..marked.content_end], style);
        check_line(&numbers, &marked.markers, &runs(), "loss")
    }

    fn outcomes(line: &str, style: Style) -> Vec<&'static str> {
        checked(line, style)
            .iter()
            .map(|c| c.outcome.as_str())
            .collect()
    }

    #[test]
    fn markers_are_read_with_any_spacing_and_case_and_nothing_else() {
        let m = read_markers(
            "Decode reached 4,920 tokens/s. % run 3: tokens_per_s",
            Style::Latex,
        )
        .unwrap();
        assert_eq!(m.content_end, 31);
        assert_eq!(
            (m.markers[0].run, m.markers[0].name.as_deref()),
            (3, Some("tokens_per_s"))
        );
        let m = read_markers("x %%  RUN   #12 :p50_ms ;run 3", Style::Latex).unwrap();
        assert_eq!(m.markers.len(), 2);
        assert_eq!(
            (m.markers[0].run, m.markers[0].name.as_deref()),
            (12, Some("p50_ms"))
        );
        assert_eq!((m.markers[1].run, m.markers[1].name.as_deref()), (3, None));
        assert_eq!(
            &"x %%  RUN   #12"[m.markers[0].run_from..m.markers[0].run_to],
            "12"
        );
        // An escaped percent is text, and the comment after it is the marker.
        let m = read_markers(
            "Hit rate 93.1\\% of requests % run 5: hit_rate",
            Style::Latex,
        )
        .unwrap();
        assert_eq!(m.content_end, 28);
        // A comment that is prose, or a marker with more after it, is no marker.
        for line in [
            "Text % run 3 was the baseline",
            "Text % run 3: tokens per s",
            "Text % run three",
            "Text % run 3;",
            "Text % run: 3",
            "Text % rune 3",
            "Text without a comment",
        ] {
            assert_eq!(read_markers(line, Style::Latex), None, "{line}");
        }
        let m = read_markers(
            "Decode reached 4,920 tokens/s. <!-- run 3: tokens_per_s -->",
            Style::Markdown,
        )
        .unwrap();
        assert_eq!(m.content_end, 30);
        let m = read_markers(
            "| 3 | 4,920 | 12.1 | <!-- Run 3: tokens_per_s --><!--run 3:p50_ms-->  ",
            Style::Markdown,
        )
        .unwrap();
        assert_eq!(
            m.markers
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            vec!["Run 3: tokens_per_s", "run 3:p50_ms"]
        );
        assert_eq!(read_markers("<!-- _class: lead -->", Style::Markdown), None);
        assert_eq!(
            read_markers("Text <!-- note: run 3 -->", Style::Markdown),
            None
        );
        // A % is no comment in Markdown, and <!-- --> none in LaTeX.
        assert_eq!(read_markers("93% % run 3", Style::Markdown), None);
        assert_eq!(read_markers("x <!-- run 3 -->", Style::Latex), None);
    }

    #[test]
    fn a_line_matches_within_rounding_to_the_digits_written() {
        assert_eq!(
            outcomes(
                "Decode reached 4,920 tokens/s. % run 3: tokens_per_s",
                Style::Latex
            ),
            ["matches"]
        );
        assert_eq!(
            outcomes(
                "Decode reached 4{,}920 tokens/s. % run 3: tokens_per_s",
                Style::Latex
            ),
            ["matches"]
        );
        assert_eq!(
            outcomes(
                "Decode reached 4\\,920\\,tokens/s. % run 3: tokens_per_s",
                Style::Latex
            ),
            ["matches"]
        );
        assert_eq!(
            outcomes(
                "Decode reached \\num{4920.4}. % run 3: tokens_per_s",
                Style::Latex
            ),
            ["matches"]
        );
        assert_eq!(
            outcomes(
                "Decode reached 4.9e3 tokens/s % run 3: tokens_per_s",
                Style::Latex
            ),
            ["matches"]
        );
        assert_eq!(
            outcomes("Median latency was 12.1ms. % run 3: p50_ms", Style::Latex),
            ["matches"]
        );
        assert_eq!(
            outcomes("Median latency was 12 ms. % run 3: p50_ms", Style::Latex),
            ["matches"]
        );
        assert_eq!(
            outcomes("Hits: 93.1\\% of requests. % run 5: hit_rate", Style::Latex),
            ["matches"]
        );
        assert_eq!(
            outcomes("Hits: **93%**. <!-- run 5: hit_rate -->", Style::Markdown),
            ["matches"]
        );
        // No name: the research's main metric.
        assert_eq!(
            outcomes("Loss fell to 2.31. % run 3", Style::Latex),
            ["matches"]
        );
        // Written to more digits than are right, it differs.
        assert_eq!(
            outcomes(
                "Decode reached 4,921 tokens/s. % run 3: tokens_per_s",
                Style::Latex
            ),
            ["differs"]
        );
    }

    #[test]
    fn a_table_row_is_checked_on_its_own_line_with_each_marker() {
        let row = "Run 3 & 4,920 & 12.1 \\\\ % run 3: tokens_per_s; run 3: p50_ms";
        assert_eq!(outcomes(row, Style::Latex), ["matches", "matches"]);
        let row = "| 3 | 4,920 | 13.4 | <!-- run 3: tokens_per_s; run 3: p50_ms -->";
        let found = checked(row, Style::Markdown);
        assert_eq!(found[0].outcome, Outcome::Matches);
        assert_eq!(found[1].outcome, Outcome::Differs);
        // The nearest number is 13.4, not 4,920, which the other marker holds.
        let chars: Vec<char> = row.chars().collect();
        let marked = read_markers(row, Style::Markdown).unwrap();
        let numbers = line_numbers(&chars[..marked.content_end], Style::Markdown);
        assert_eq!(
            numbers[found[1].number.as_ref().unwrap().index]
                .number
                .written,
            "13.4"
        );
    }

    #[test]
    fn what_is_not_prose_is_not_a_number_of_the_paper() {
        let numbers = |line: &str, style| {
            let chars: Vec<char> = line.chars().collect();
            line_numbers(&chars, style)
                .into_iter()
                .map(|n| n.number.written)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            numbers("See Fig.~\\ref{fig:2}, \\cite{a2020}; \\includegraphics[width=0.7\\linewidth]{figs/p3.png} run 3 gave 4,920", Style::Latex),
            ["4,920"]
        );
        assert_eq!(
            numbers("\\begin{column}{0.5\\textwidth} 12.1", Style::Latex),
            ["12.1"]
        );
        assert_eq!(
            numbers(
                "![w:300](figures/plot2.png) [run 4](https://x.org/7) gave 5,110",
                Style::Markdown
            ),
            ["5,110"]
        );
    }

    #[test]
    fn every_outcome_is_named() {
        assert_eq!(
            outcomes("Text 1. % run 12: tokens_per_s", Style::Latex),
            ["no-run"]
        );
        assert_eq!(
            outcomes("Text 1. % run 3: tok_s", Style::Latex),
            ["no-value"]
        );
        assert_eq!(
            outcomes("Text 10. % run 4: tokens_per_s", Style::Latex),
            ["unfinished"]
        );
        assert_eq!(
            outcomes("Text 10. % run 6: tokens_per_s", Style::Latex),
            ["unfinished"]
        );
        let differs = checked(
            "Decode reached 4,870 tokens/s. % run 3: tokens_per_s",
            Style::Latex,
        );
        assert_eq!(differs[0].outcome, Outcome::Differs);
        assert_eq!(differs[0].printed, Some(4920.4));
        let relative = differs[0].number.as_ref().unwrap().relative;
        assert!((relative - 0.01025).abs() < 0.0001, "{relative}");
        // No number at all: it differs with nothing to replace.
        let none = checked("Decode was fast. % run 3: tokens_per_s", Style::Latex);
        assert_eq!(
            (none[0].outcome, none[0].number.clone()),
            (Outcome::Differs, None)
        );
    }

    #[test]
    fn a_newer_completed_run_of_the_same_experiment_is_named() {
        // Run 7 ran run 3's experiment and printed the value; run 5 ran another.
        let found = checked(
            "Decode reached 4,920 tokens/s. % run 3: tokens_per_s",
            Style::Latex,
        );
        assert_eq!(found[0].outcome, Outcome::Matches);
        assert_eq!(
            found[0].newer.as_ref().map(|n| (n.0, n.1)),
            Some((7, 5012.0))
        );
        // Run 7 printed no p50_ms: no newer run for that value.
        assert_eq!(
            checked("12.1 ms % run 3: p50_ms", Style::Latex)[0].newer,
            None
        );
        // Run 5's experiment has no run after it; run 4 failed and run 5 came after it.
        assert_eq!(
            checked("5,110 % run 5: tokens_per_s", Style::Latex)[0].newer,
            None
        );
        let failed = checked(
            "Decode reached 10 tokens/s. % run 4: tokens_per_s",
            Style::Latex,
        );
        assert_eq!(failed[0].outcome, Outcome::Unfinished);
        assert_eq!(failed[0].newer.as_ref().map(|n| n.0), Some(5));
        // A running run is not a newer result.
        let mut more = runs();
        more.insert(8, run(1, "running", &[("tokens_per_s", 1.0)]));
        assert_eq!(newer(&more, 3, "tokens_per_s").map(|n| n.0), Some(7));
    }

    #[test]
    fn a_fix_writes_the_value_as_the_number_was_written() {
        assert_eq!(format_like("4,870", 4920.4), "4,920");
        assert_eq!(format_like("4{,}870", 4920.4), "4{,}920");
        assert_eq!(format_like("4\\,870", 15012.0), "15\\,012");
        assert_eq!(format_like("4870", 4920.4), "4920");
        assert_eq!(format_like("12.3", 12.14), "12.1");
        assert_eq!(format_like("2.310", 2.2), "2.200");
        assert_eq!(format_like("1.2e-3", 0.00153), "1.5e-3");
        assert_eq!(format_like("2E5", 312000.0), "3E5");
        assert_eq!(format_like("−0.4", -0.52), "−0.5");
        assert_eq!(format_like("-12", -3.0), "-3");
        assert_eq!(format_like("950", 1234567.0), "1234567");
        assert_eq!(format_like("1,000", 1234567.0), "1,234,567");
        assert_eq!(format_like("0.5", -0.01), "0.0");
    }

    #[test]
    fn items_carry_the_fixes_in_the_units_the_editor_counts() {
        let texts = vec![(
            "paper/main.tex".to_owned(),
            "\\section{Results}\n— Decode reached 4,870 tokens/s. % run 3: tokens_per_s\nHits 92.0\\% % run 5: hit_rate\n".to_owned(),
        )];
        let items = check_texts(&texts, &runs(), "loss");
        assert_eq!(items.len(), 2);
        let first = &items[0];
        assert_eq!(
            (first["line"].as_u64(), first["outcome"].as_str()),
            (Some(2), Some("differs"))
        );
        assert_eq!(first["printed"], "4920.4");
        assert_eq!(first["sentence"], "— Decode reached 4,870 tokens/s.");
        assert_eq!(first["fix"]["label"], "Use 4,920");
        // The dash is one unit in UTF-16 as in characters; the number starts at 17.
        assert_eq!(
            first["fix"]["edits"][0],
            json!({"from": 17, "to": 22, "text": "4,920"})
        );
        let newer = &first["newer"];
        assert_eq!(
            (newer["run"].as_i64(), newer["printed"].as_str()),
            (Some(7), Some("5012"))
        );
        assert_eq!(
            newer["fix"]["edits"],
            json!([{"from": 39, "to": 40, "text": "7"}, {"from": 17, "to": 22, "text": "5,012"}])
        );
        let second = &items[1];
        assert_eq!(second["outcome"], "differs");
        assert_eq!(second["fix"]["edits"][0]["text"], "93.1");
        // A label reads as a reader would; the edit keeps the LaTeX.
        let latex = vec![(
            "paper/main.tex".to_owned(),
            "Decode & 4{,}870 \\\\ % run 3\n".to_owned(),
        )];
        let fix = &check_texts(&latex, &runs(), "tokens_per_s")[0]["fix"];
        assert_eq!(fix["label"], "Use 4,920");
        assert_eq!(fix["edits"][0]["text"], "4{,}920");
        let counts = counts(&items);
        assert_eq!(
            (counts["differs"].as_u64(), counts["newer"].as_u64()),
            (Some(2), Some(1))
        );
        // Code blocks in a deck are passed over.
        let deck = vec![(
            "talk/slides.md".to_owned(),
            "```\n1 <!-- run 3 -->\n```\nLoss 2.31 <!-- run 3 -->\n".to_owned(),
        )];
        let items = check_texts(&deck, &runs(), "loss");
        assert_eq!((items.len(), items[0]["line"].as_u64()), (1, Some(4)));
        assert_eq!(items[0]["outcome"], "matches");
    }

    #[test]
    fn the_sentence_is_the_one_with_the_number() {
        assert_eq!(
            sentence(
                "We ran it twice. Decode reached 4,920 tokens/s. That is fast. ",
                Some(31)
            ),
            "Decode reached 4,920 tokens/s."
        );
        assert_eq!(
            sentence("Run 3 & 4,920 & 12.1 \\\\ ", Some(8)),
            "Run 3 & 4,920 & 12.1"
        );
    }
}
