//! A project's papers in its chats. A chat in a project reads and changes a paper's
//! files with these tools, on the project's main, which is what the Paper tab shows:
//! the chat needs no workspace, and every chat of the project works on the same
//! files. A change is one commit by the person, as Save on the Paper tab makes, with
//! the trailers that lead from the history back to the chat.

use super::{as_text, file_kind, with_trailer, Paper, PAPER};
use crate::code::{
    self,
    repo::Repo,
    write::{self, Edit, Written},
};
use crate::projects::VISIBLE;
use crate::sandbox::tools::{numbered, replace, required};
use crate::{auth::Identity, error::ApiError};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

pub const READ: &str = "paper_read";
pub const WRITE: &str = "paper_write";
pub const EDIT: &str = "paper_edit";

/// The most changes one reply saves: each is a commit in the project's history.
pub const MAX_CHANGES: usize = 30;
/// The files of one paper a listing names.
const MAX_LISTED: usize = 200;
/// The lines one read returns unless the call asks for fewer.
const READ_LINES: usize = 2000;
const MAX_MESSAGE: usize = 200;

pub fn is_tool(name: &str) -> bool {
    matches!(name, READ | WRITE | EDIT)
}

/// True for the tools that save to the project.
pub fn changes(name: &str) -> bool {
    matches!(name, WRITE | EDIT)
}

pub fn definitions() -> Vec<Value> {
    let path = json!({"type":"string","description":"The file's path in the project, as the list of papers gives it, such as paper/main.tex"});
    let message = json!({"type":"string","description":"One line saying what changed, in the person's terms, for the project's history"});
    vec![
        json!({"type":"function","function":{"name":READ,
            "description":"Read a file of one of this project's papers or slides as it is saved in the project, which is the text the Paper tab shows. Without a path it lists each paper with its files. Each line comes back prefixed with its line number and a colon, like `12: text`; the prefix is not part of the file. Long files come back in windows: the result ends by saying which offset to read next.",
            "parameters":{"type":"object","properties":{
                "path": path,
                "offset":{"type":"integer","minimum":1,"description":"First line to read, from 1. Defaults to 1."},
                "limit":{"type":"integer","minimum":1,"description":"The most lines to read."}},
            "additionalProperties":false}}}),
        json!({"type":"function","function":{"name":EDIT,
            "description":"Change part of a file of one of this project's papers or slides: old_text is replaced with new_text in the saved text, and the result is saved to the project under the person's name, so the Paper tab shows it at once. Use it when the person asks you to add to, fix or rewrite part of a paper. Read the file with paper_read first and copy old_text from it exactly, without the line-number prefixes, with enough surrounding lines that it occurs only once (or set replace_all). To add text, give the line it goes after as old_text, and that line followed by the new text as new_text.",
            "parameters":{"type":"object","properties":{
                "path": path,
                "old_text":{"type":"string"},
                "new_text":{"type":"string"},
                "replace_all":{"type":"boolean","description":"Replace every occurrence of old_text."},
                "message": message},
            "required":["path","old_text","new_text"],"additionalProperties":false}}}),
        json!({"type":"function","function":{"name":WRITE,
            "description":"Create a text file in the folder of one of this project's papers or slides, or replace one completely, with the full new content. It is saved to the project under the person's name, so the Paper tab shows it at once. For a change to part of a file use paper_edit. Text files only, such as .tex, .bib, .sty and .md: a figure is added on the Paper tab.",
            "parameters":{"type":"object","properties":{
                "path": path,
                "content":{"type":"string","description":"The file's whole new text"},
                "message": message},
            "required":["path","content"],"additionalProperties":false}}}),
    ]
}

/// What one call returns.
pub struct Called {
    pub ok: bool,
    /// What the model reads.
    pub output: String,
    /// What the reply's trace shows.
    pub summary: String,
    pub detail: String,
    /// The paper a change was saved to, for the reply's link to the Paper tab.
    pub paper: Option<Value>,
}

fn arg<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or("")
}

/// What the trace says while a call runs.
pub fn doing(name: &str, arguments: &str) -> String {
    let args: Value = serde_json::from_str(arguments).unwrap_or(json!({}));
    let path = arg(&args, "path").trim();
    match (name, path.is_empty()) {
        (READ, true) => "Looking at the project's papers".into(),
        (READ, false) => format!("Reading {}", short(path)),
        (_, true) => "Changing a paper".into(),
        (_, false) => format!("Saving {}", short(path)),
    }
}

fn short(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    if line.chars().count() > 120 {
        format!("{}…", line.chars().take(120).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// An error's words for the model: the request's own fault as it is told to people,
/// anything else without the server's details.
fn told(error: ApiError) -> String {
    if error.0.is_client_error() {
        error.1
    } else {
        "The project's files could not be reached just now. Try once more, then tell the person."
            .into()
    }
}

/// The project's papers, when person `user` may use the project.
async fn papers(pool: &PgPool, user: Uuid, project: Uuid) -> Result<Vec<Paper>, String> {
    sqlx::query_as::<_, Paper>(sqlx::AssertSqlSafe(format!(
        "{PAPER} WHERE pp.project_id = $2 AND {VISIBLE} ORDER BY pp.created_at LIMIT 10"
    )))
    .bind(user)
    .bind(project)
    .fetch_all(pool)
    .await
    .map_err(|e| told(e.into()))
}

fn named(papers: &[Paper]) -> String {
    papers
        .iter()
        .map(|p| format!("“{}” at {}", p.title, p.main_path()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The paper a path belongs to and the path made plain. A path inside a paper's
/// folder is that paper's (the deepest folder when papers nest); one that is in no
/// paper's folder is read as relative to the folder of the project's only paper.
fn place<'a>(papers: &'a [Paper], path: &str) -> Result<(&'a Paper, String), String> {
    let asked = path.trim();
    if asked.is_empty() {
        return Err(format!(
            "Give the file's path. This project's papers: {}.",
            named(papers)
        ));
    }
    let plain = write::normalize(asked).map_err(told)?;
    let inside = papers
        .iter()
        .filter(|p| write::within(&p.folder, &plain).is_ok())
        .max_by_key(|p| p.folder.len());
    if let Some(paper) = inside {
        return Ok((paper, plain));
    }
    if let [only] = papers {
        if let Ok(path) = write::within(&only.folder, &super::join(&only.folder, &plain)) {
            return Ok((only, path));
        }
    }
    Err(format!(
        "{plain} is not in a paper's folder. This project's papers: {}. A file of a paper is in the folder of its main file.",
        named(papers)
    ))
}

async fn load(pool: &PgPool, project: Uuid) -> Result<(Repo, String), String> {
    let mut db = pool.acquire().await.map_err(|e| told(e.into()))?;
    let server = Repo::load(&mut db, project).await.map_err(told)?;
    drop(db);
    let main = server.main.clone().ok_or("The project has no files yet.")?;
    Ok((server, main))
}

/// A text file's saved text, or None when nothing is at the path.
async fn text_at(server: &Repo, main: &str, path: &str) -> Result<Option<String>, String> {
    let found = server.entries(main, &[path]).await.map_err(told)?;
    let Some(entry) = found.into_iter().find(|e| e.path == path) else {
        return Ok(None);
    };
    if !entry.is_file() {
        return Err(format!(
            "{path} is a folder or a link, not a file. Call paper_read without a path to see the files."
        ));
    }
    if entry.size.unwrap_or(0) > write::MAX_TEXT as i64 {
        return Err(format!(
            "{path} is larger than 500,000 bytes, too large to read or change here."
        ));
    }
    let bytes = server
        .read_file(main, path)
        .await
        .map_err(told)?
        .unwrap_or_default();
    as_text(bytes)
        .map(Some)
        .ok_or_else(|| format!("{path} is not a text file."))
}

async fn list(pool: &PgPool, project: Uuid, papers: &[Paper]) -> Result<String, String> {
    let (server, main) = load(pool, project).await?;
    let mut out = String::new();
    for paper in papers {
        let what = match (paper.kind.as_str(), paper.format.as_deref()) {
            ("slides", Some("marp")) => "Marp slides",
            ("slides", _) => "Beamer slides",
            _ => "a LaTeX paper",
        };
        out.push_str(&format!(
            "“{}”, {what}, main file {}:\n",
            paper.title,
            paper.main_path()
        ));
        let files = server
            .files_under(&main, &paper.folder)
            .await
            .map_err(told)?;
        let files: Vec<_> = files.iter().filter(|e| e.is_file()).collect();
        for file in files.iter().take(MAX_LISTED) {
            out.push_str(&format!(
                "- {} ({}, {} bytes)\n",
                file.path,
                file_kind(&file.path),
                file.size.unwrap_or(0)
            ));
        }
        if files.len() > MAX_LISTED {
            out.push_str(&format!("… and {} more files\n", files.len() - MAX_LISTED));
        }
        if files.is_empty() {
            out.push_str("(no files saved yet)\n");
        }
    }
    out.push_str("Read a text file with paper_read and its path.");
    Ok(out)
}

async fn read(
    pool: &PgPool,
    project: Uuid,
    papers: &[Paper],
    args: &Value,
) -> Result<(String, String, String), String> {
    if arg(args, "path").trim().is_empty() {
        let out = list(pool, project, papers).await?;
        return Ok((
            out,
            "Looked at the project's papers".into(),
            format!(
                "{} paper{}",
                papers.len(),
                if papers.len() == 1 { "" } else { "s" }
            ),
        ));
    }
    let (paper, path) = place(papers, arg(args, "path"))?;
    let (server, main) = load(pool, project).await?;
    if file_kind(&path) == "figure" {
        return Err(format!("{path} is a figure, which cannot be read as text."));
    }
    let Some(text) = text_at(&server, &main, &path).await? else {
        return Err(format!(
            "There is no {path} in “{}”. Call paper_read without a path to see its files.",
            paper.title
        ));
    };
    let number = |key: &str, default: usize| {
        args.get(key)
            .and_then(Value::as_u64)
            .map_or(default, |n| (n as usize).clamp(1, READ_LINES))
    };
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .map_or(1, |n| n.max(1) as usize);
    let (out, detail) = numbered(&text, offset, number("limit", READ_LINES), false);
    Ok((out, format!("Read {path}"), detail))
}

/// What a saved change tells the model and the trace.
struct Saved {
    path: String,
    paper: Value,
    /// False when the text was already what was asked for.
    moved: bool,
    marp: bool,
    draft: bool,
}

/// One line for the history, from the model's own or made from the path.
fn message_for(given: &str, path: &str, existed: bool) -> String {
    let line: String = given
        .trim()
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_MESSAGE)
        .collect();
    if line.trim().is_empty() {
        format!("{} {path}", if existed { "Update" } else { "Add" })
    } else {
        line.trim().to_owned()
    }
}

/// Saves one file of a paper as a commit on main by the person. `make` gives the
/// new text from the saved one (None when the file is new); it runs again on the
/// newer text when someone else saved in between.
#[allow(clippy::too_many_arguments)]
async fn save(
    pool: &PgPool,
    user: &Identity,
    project: Uuid,
    chat: Uuid,
    papers: &[Paper],
    asked: &str,
    message: &str,
    make: impl Fn(&str, Option<&str>) -> Result<String, String>,
) -> Result<Saved, String> {
    let (paper, path) = place(papers, asked)?;
    match file_kind(&path) {
        "text" => {}
        "figure" => {
            return Err(format!(
                "{path} is a figure. Figures are added on the Paper tab, or come from a workspace when it is synced with the project."
            ))
        }
        _ => {
            return Err(format!(
                "{path} is not a kind of text file a paper keeps. Use a name ending in .tex, .bib, .sty, .cls, .md, .txt or .csv."
            ))
        }
    }
    let draft: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3)",
    )
    .bind(paper.id)
    .bind(user.id)
    .bind(&path)
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    let saved = |moved: bool| Saved {
        path: path.clone(),
        paper: json!({"id": paper.id, "projectId": paper.project_id, "title": paper.title, "kind": paper.kind}),
        moved,
        marp: paper.is_marp(),
        draft,
    };
    for _ in 0..3 {
        let (server, main) = load(pool, project).await?;
        let current = text_at(&server, &main, &path).await?;
        let mut text = make(&path, current.as_deref())?;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if text.len() > write::MAX_TEXT || text.contains('\0') {
            return Err("A text file may be up to 500,000 bytes, with no NUL bytes.".into());
        }
        if current.as_deref() == Some(text.as_str()) {
            return Ok(saved(false));
        }
        let message = format!(
            "{}{}",
            with_trailer(&message_for(message, &path, current.is_some()), paper.id),
            code::trailers(pool, chat).await.replacen("\n\n", "\n", 1)
        );
        let written = write::commit(
            pool,
            project,
            user.id,
            Some(&main),
            &[Edit {
                path: path.clone(),
                content: Some(text.into_bytes()),
            }],
            &code::author(user),
            &message,
        )
        .await
        .map_err(told)?;
        match written {
            Written::Stale => continue,
            Written::Moved { .. } => return Ok(saved(true)),
            Written::Unchanged { .. } => return Ok(saved(false)),
        }
    }
    Err("Others kept saving to the project at the same moment. Try again.".into())
}

/// What the model is told after a save.
fn told_saved(saved: &Saved, workspace: bool) -> String {
    if !saved.moved {
        return format!("{} already had that text, so nothing changed.", saved.path);
    }
    let mut out = format!(
        "Saved {} to the project: the Paper tab shows it now.",
        saved.path
    );
    if !saved.marp {
        out.push_str(" The PDF there is rebuilt when the person presses Build.");
    }
    if saved.draft {
        out.push_str(" The person has unsaved changes of their own to this file on the Paper tab; the two are combined when they save there.");
    }
    if workspace {
        out.push_str(" This workspace's copy of the file changes at its next sync.");
    }
    out
}

/// Runs one of the paper tools for a chat in `project`. `workspace` says the chat
/// has one, whose own copy of the files a save here does not change.
pub async fn call(
    pool: &PgPool,
    user: &Identity,
    project: Uuid,
    chat: Uuid,
    workspace: bool,
    name: &str,
    arguments: &str,
) -> Called {
    let failed = |summary: String, why: String| Called {
        ok: false,
        output: format!("Error: {why}"),
        summary,
        detail: why,
        paper: None,
    };
    let args: Value = match serde_json::from_str(arguments) {
        Ok(args @ Value::Object(_)) => args,
        _ => {
            return failed(
                "Could not use the paper".into(),
                "The arguments were not a JSON object.".into(),
            )
        }
    };
    let asked = short(arg(&args, "path"));
    let failing = match (name, asked.is_empty()) {
        (READ, true) => "Could not list the project's papers".to_owned(),
        (READ, false) => format!("Could not read {asked}"),
        (_, true) => "Could not change the paper".to_owned(),
        (_, false) => format!("Could not save {asked}"),
    };
    let papers = match papers(pool, user.id, project).await {
        Ok(papers) if papers.is_empty() => {
            return failed(
                failing,
                "This project has no paper or slides. Suggest starting one.".into(),
            )
        }
        Ok(papers) => papers,
        Err(why) => return failed(failing, why),
    };
    if name == READ {
        return match read(pool, project, &papers, &args).await {
            Ok((output, summary, detail)) => Called {
                ok: true,
                output,
                summary,
                detail,
                paper: None,
            },
            Err(why) => failed(failing, why),
        };
    }
    let (result, verb, detail) = if name == WRITE {
        let content = match required(&args, "content") {
            Ok(content) => content.to_owned(),
            Err(why) => return failed(failing, why),
        };
        let lines = content.lines().count();
        let result = save(
            pool,
            user,
            project,
            chat,
            &papers,
            arg(&args, "path"),
            arg(&args, "message"),
            |_, _| Ok(content.clone()),
        )
        .await;
        (result, "Wrote", format!("{lines} lines"))
    } else {
        let (old, new) = match (required(&args, "old_text"), required(&args, "new_text")) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(why), _) | (_, Err(why)) => return failed(failing, why),
        };
        if old.is_empty() {
            return failed(
                failing,
                "old_text must not be empty. To create a file, use paper_write.".into(),
            );
        }
        if old == new {
            return failed(
                failing,
                "old_text and new_text are the same, so there is nothing to change.".into(),
            );
        }
        let all = args
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result = save(
            pool,
            user,
            project,
            chat,
            &papers,
            arg(&args, "path"),
            arg(&args, "message"),
            |path, current| {
                let Some(current) = current else {
                    return Err(format!(
                        "There is no {path} yet. Create it with paper_write, or call paper_read without a path to see the files."
                    ));
                };
                replace(current, old, new, all).map_err(|e| e.replace("read_file", "paper_read"))
            },
        )
        .await;
        let detail = format!(
            "-{} +{} lines",
            old.lines().count().max(1),
            new.lines().count()
        );
        (result, "Edited", detail)
    };
    match result {
        Ok(saved) => Called {
            ok: true,
            output: told_saved(&saved, workspace),
            summary: format!("{verb} {}", saved.path),
            detail: if saved.moved {
                detail
            } else {
                "no change".into()
            },
            paper: saved.moved.then(|| {
                let mut paper = saved.paper.clone();
                paper["path"] = json!(saved.path);
                paper
            }),
        },
        Err(why) => failed(failing, why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn paper(title: &str, folder: &str, main: &str) -> Paper {
        Paper {
            id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            kind: "paper".into(),
            format: None,
            title: title.into(),
            folder: folder.into(),
            main_file: main.into(),
            template: None,
            created_by: None,
            creator_name: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn a_path_finds_its_paper() {
        let papers = [
            paper("Reefs", "paper", "main.tex"),
            paper("Talk", "slides", "slides.md"),
        ];
        let (found, path) = place(&papers, "paper//sections/intro.tex").unwrap();
        assert_eq!(
            (found.title.as_str(), path.as_str()),
            ("Reefs", "paper/sections/intro.tex")
        );
        let (found, path) = place(&papers, " slides/slides.md ").unwrap();
        assert_eq!(
            (found.title.as_str(), path.as_str()),
            ("Talk", "slides/slides.md")
        );
        // Outside every paper's folder, and with two papers there is no telling which.
        let why = place(&papers, "main.tex").unwrap_err();
        assert!(
            why.contains("paper/main.tex") && why.contains("slides/slides.md"),
            "{why}"
        );
        assert!(place(&papers, "src/train.py").is_err());
        assert!(place(&papers, "paper/../../etc/passwd").is_err());
        assert!(place(&papers, "paper/.git/config").is_err());
        assert!(place(&papers, "")
            .unwrap_err()
            .contains("Give the file's path"));
    }

    #[test]
    fn a_path_without_the_folder_is_the_only_papers() {
        let papers = [paper("Reefs", "paper", "main.tex")];
        let (_, path) = place(&papers, "main.tex").unwrap();
        assert_eq!(path, "paper/main.tex");
        let (_, path) = place(&papers, "sections/intro.tex").unwrap();
        assert_eq!(path, "paper/sections/intro.tex");
        assert!(place(&papers, "../notes.tex").is_err());
    }

    #[test]
    fn the_deepest_folder_wins_when_papers_nest() {
        let papers = [
            paper("Whole", "", "main.tex"),
            paper("Part", "appendix", "main.tex"),
        ];
        assert_eq!(place(&papers, "appendix/a.tex").unwrap().0.title, "Part");
        assert_eq!(place(&papers, "intro.tex").unwrap().0.title, "Whole");
    }

    #[test]
    fn a_message_is_one_plain_line() {
        assert_eq!(
            message_for("", "paper/main.tex", true),
            "Update paper/main.tex"
        );
        assert_eq!(
            message_for("  ", "paper/new.tex", false),
            "Add paper/new.tex"
        );
        assert_eq!(
            message_for("Add related work\n\nObleth-Chat: x", "p", true),
            "Add related work"
        );
        assert_eq!(
            message_for(&"a".repeat(500), "p", true).chars().count(),
            MAX_MESSAGE
        );
    }

    #[test]
    fn the_tools_are_named_and_only_two_save() {
        let names: Vec<String> = definitions()
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, [READ, EDIT, WRITE]);
        assert!(names.iter().all(|n| is_tool(n)));
        assert!(!changes(READ) && changes(EDIT) && changes(WRITE));
        assert!(!is_tool("read_paper"));
    }
}
