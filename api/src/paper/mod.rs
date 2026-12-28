//! Papers in a project: LaTeX kept as ordinary files in the project's code on main,
//! in a folder of the paper's own, so a project chat's assistant reads and edits them
//! through its workspace and they leave with the code. Slides are kept the same way,
//! as a second kind: a Beamer deck is LaTeX built as a paper is, and a Marp deck is
//! Markdown that the person's browser draws, so it is never built here. The Paper tab writes them in
//! the browser without a workspace: each person's unsaved text is kept on the server
//! per file as they type (a draft, with the main it began from), and Save commits that
//! person's drafts on main as them, combining each file with what others saved since
//! (a three-way merge) and stopping for the person to choose when both changed the
//! same lines. Several people may write one paper; nobody types into anybody else's
//! text, and each sees quietly who else has unsaved changes in a file.
//!
//! Building runs TeX in the person's own workspace pod, never on this server (see
//! `build`); comments sit in the margin on words of a file (see `comments`); numbers
//! that came from research runs are checked against them (see `numbers`). Whoever
//! may use the project may read, write, build and comment: group members trust each
//! other, and a paper's files have no permissions of their own.

pub mod build;
pub mod comments;
pub mod log;
pub mod numbers;
pub mod tools;

use crate::code::{
    self,
    repo::{self, Repo},
    write::{self, Edit, Written},
};
use crate::projects::VISIBLE;
use crate::{auth::Identity, error::ApiError, AppState};
use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::Response,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use std::collections::BTreeMap;
use uuid::Uuid;

/// Papers and slides a project may list, together.
pub const MAX_PAPERS: i64 = 10;
pub const MAX_TITLE: usize = 200;
/// Files with unsaved changes one person may have in one paper.
pub const MAX_DRAFTS: i64 = 100;
/// The longest commit message.
const MAX_MESSAGE: usize = 2000;
/// Folders tried for a new paper, and new slides, when none is named.
const DEFAULT_FOLDER: &str = "paper";
const SLIDES_FOLDER: &str = "slides";

/// The skeletons a paper may start from: a `main.tex` each, and one `refs.bib`.
pub const TEMPLATES: [(&str, &str, &str); 3] = [
    (
        "article",
        "a plain article",
        include_str!("skeletons/article/main.tex"),
    ),
    (
        "acm",
        "the ACM conference template",
        include_str!("skeletons/acm/main.tex"),
    ),
    (
        "ieee",
        "the IEEE conference template",
        include_str!("skeletons/ieee/main.tex"),
    ),
];
pub const REFERENCES: &str = include_str!("skeletons/refs.bib");

/// The skeletons slides may start from, by format: the file it builds or draws, and
/// its text. Marp's draws a figure kept beside it.
pub const DECKS: [(&str, &str, &str, &str); 2] = [
    (
        "beamer",
        "a Beamer deck",
        "main.tex",
        include_str!("skeletons/beamer/main.tex"),
    ),
    (
        "marp",
        "a Marp deck",
        "slides.md",
        include_str!("skeletons/marp/slides.md"),
    ),
];
pub const MARP_FIGURE: (&str, &[u8]) = (
    "figures/placeholder.svg",
    include_bytes!("skeletons/marp/figures/placeholder.svg"),
);

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/projects/{id}/papers",
            get(list)
                .post(start)
                // A new paper's text and references hold up to 500,000 bytes each,
                // escaped in JSON.
                .layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/api/projects/{id}/papers/{paper}",
            get(read).patch(rename).delete(remove),
        )
        .route("/api/projects/{id}/papers/{paper}/state", get(state_route))
        .route("/api/projects/{id}/papers/{paper}/file", get(file))
        .route("/api/projects/{id}/papers/{paper}/files", post(files))
        .route(
            "/api/projects/{id}/papers/{paper}/draft",
            axum::routing::put(put_draft)
                .delete(discard_draft)
                // A draft holds up to 500,000 bytes of text, escaped in JSON.
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route("/api/projects/{id}/papers/{paper}/save", post(save))
        .route(
            "/api/projects/{id}/papers/{paper}/figures",
            // The upload reads its own body, after sign-in.
            get(figure)
                .post(upload_figure)
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/api/projects/{id}/papers/{paper}/build",
            get(build::state_route).post(start_build),
        )
        .route(
            "/api/projects/{id}/papers/{paper}/numbers",
            get(numbers::route),
        )
        .route(
            "/api/projects/{id}/papers/{paper}/pdf",
            get(build::pdf_route),
        )
        .route(
            "/api/projects/{id}/papers/{paper}/comments",
            get(comments::list_route).post(comments::create_route),
        )
        .route(
            "/api/projects/{id}/papers/{paper}/comments/{comment}",
            axum::routing::patch(comments::update_route).delete(comments::remove_route),
        )
        .with_state(state)
}

/// A paper's record, or a deck's: kind is paper or slides, and slides have a format,
/// beamer or marp.
#[derive(FromRow, Debug, Clone)]
pub struct Paper {
    pub id: Uuid,
    pub project_id: Uuid,
    pub kind: String,
    pub format: Option<String>,
    pub title: String,
    pub folder: String,
    pub main_file: String,
    pub template: Option<String>,
    pub created_by: Option<Uuid>,
    pub creator_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const PAPER: &str =
    "SELECT pp.id, pp.project_id, pp.kind, pp.format, pp.title, pp.folder, pp.main_file, pp.template,
        pp.created_by, COALESCE(NULLIF(u.display_name, ''), u.username) AS creator_name,
        pp.created_at, pp.updated_at
    FROM project_papers pp JOIN projects p ON p.id = pp.project_id
    LEFT JOIN users u ON u.id = pp.created_by";

impl Paper {
    /// The main file's path in the project.
    pub fn main_path(&self) -> String {
        join(&self.folder, &self.main_file)
    }
    /// Slides drawn in the browser, which have nothing to build.
    pub fn is_marp(&self) -> bool {
        self.format.as_deref() == Some("marp")
    }
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "projectId": self.project_id,
            "kind": self.kind,
            "format": self.format,
            "title": self.title,
            "folder": self.folder,
            "mainFile": self.main_file,
            "mainPath": self.main_path(),
            "template": self.template,
            "createdBy": self.created_by.map(|id| json!({"id": id, "name": self.creator_name.clone().unwrap_or_default()})),
            "createdAt": self.created_at,
            "updatedAt": self.updated_at,
        })
    }
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// The part of a project chat's system text about the project's papers and slides,
/// when it has any: what each is, where its main file is, and how this chat can change
/// one (`workspace` says the chat has a workspace). With research in the project too,
/// it says how to mark a number taken from a run (see `numbers`).
pub async fn prompt(pool: &PgPool, project: Uuid, tools: bool, workspace: bool) -> Option<String> {
    let papers: Vec<(String, String, Option<String>, String, String)> = sqlx::query_as(
        "SELECT title, kind, format, folder, main_file FROM project_papers WHERE project_id = $1 ORDER BY created_at LIMIT 10",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .ok()?;
    if papers.is_empty() {
        return None;
    }
    let list: Vec<String> = papers
        .iter()
        .map(|(title, kind, format, folder, main)| {
            let what = match (kind.as_str(), format.as_deref()) {
                ("slides", Some("marp")) => "Marp slides (Markdown)",
                ("slides", _) => "Beamer slides (LaTeX)",
                _ => "a LaTeX paper",
            };
            format!("- “{title}”: {what}, {}", join(folder, main))
        })
        .collect();
    let mut text = format!(
        "# Papers and slides\nThis project's papers and slides are files in its code, which its people write on the project's Paper tab:\n{}",
        list.join("\n")
    );
    // Without this, a model asked to change a paper writes the new text in its reply,
    // or edits a workspace copy the Paper tab never sees and says it is done.
    if tools {
        text.push_str("\nRead one with paper_read, and change one with paper_edit, or paper_write for a new file or a whole new text. They work on the project's shared files, which every chat in the project and the Paper tab see, so a change is on the Paper tab at once, saved under the person's name. When the person asks you to add to or change one of these, do it with these tools after reading the file, not by writing the new text in your reply; then say in a sentence or two what you changed.");
        if workspace {
            text.push_str(" This workspace holds its own copy of those files, only as new as its last sync: change a paper's text with paper_edit, not in the workspace. A file you make here for a paper, such as a figure, reaches the Paper tab when the workspace is synced with the project.");
        }
    } else if workspace {
        text.push_str("\nTo change one, edit its files in this workspace. The Paper tab shows the project's shared code, so a change reaches it, and what others saved there reaches this workspace, when the workspace is synced with the project: say so, and sync when the person asks.");
    } else {
        text.push_str("\nThis chat has no workspace, so you cannot change their files: write the new text in your reply for the person to paste on the Paper tab.");
    }
    let research: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM research WHERE project_id = $1)")
            .bind(project)
            .fetch_one(pool)
            .await
            .unwrap_or(false);
    if research {
        text.push_str("\nWhen you write a number a research run printed into one of them, end that line with a marker naming the run and the value, `% run 3: tokens_per_s` in LaTeX or `<!-- run 3: tokens_per_s -->` in Markdown, so the number is checked against the run.");
    }
    Some(text)
}

/// The project's name, when person `user` may use it.
pub async fn visible(pool: &PgPool, user: Uuid, project: Uuid) -> Result<(), ApiError> {
    code::history::visible(pool, user, project)
        .await
        .map(|_| ())
}

/// The paper, when person `user` may use its project. Not found otherwise, so a
/// person outside the project cannot tell a paper exists.
pub async fn paper_of(
    pool: &PgPool,
    user: Uuid,
    project: Uuid,
    paper: Uuid,
) -> Result<Paper, ApiError> {
    sqlx::query_as::<_, Paper>(sqlx::AssertSqlSafe(format!(
        "{PAPER} WHERE pp.id = $2 AND pp.project_id = $3 AND {VISIBLE}"
    )))
    .bind(user)
    .bind(paper)
    .bind(project)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)
}

fn clean_title(title: &str) -> Result<String, ApiError> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE || title.chars().any(char::is_control)
    {
        return Err(ApiError::bad("Give it a title of up to 200 characters"));
    }
    Ok(title.to_owned())
}

/// Text given for a new paper's file, when there is any: within what a text file
/// here may hold. Empty text means the skeleton's.
fn given<'a>(text: Option<&'a str>, what: &str) -> Result<Option<&'a str>, ApiError> {
    match text.filter(|t| !t.trim().is_empty()) {
        Some(text) if text.len() > write::MAX_TEXT => {
            Err(ApiError::bad(format!("{what} may be up to 500,000 bytes")))
        }
        Some(text) if text.contains('\0') => Err(ApiError::bad(format!("{what} is not text"))),
        text => Ok(text),
    }
}

/// True while the project may list another paper or slides.
pub async fn room(pool: &PgPool, project: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM project_papers WHERE project_id = $1")
        .bind(project)
        .fetch_one(pool)
        .await
        .is_ok_and(|count| count < MAX_PAPERS)
}

fn clean_message(message: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(m) = message.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if m.chars().count() > MAX_MESSAGE || m.contains('\0') {
        return Err(ApiError::bad("Keep the message under 2,000 characters"));
    }
    Ok(Some(m.to_owned()))
}

/// A commit message with the trailer that names the paper.
pub(crate) fn with_trailer(message: &str, paper: Uuid) -> String {
    format!("{message}\n\nObleth-Paper: {paper}")
}

async fn list(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    visible(pool, user.id, project).await?;
    let papers = sqlx::query_as::<_, Paper>(sqlx::AssertSqlSafe(format!(
        "{PAPER} WHERE pp.project_id = $2 AND {VISIBLE} ORDER BY pp.created_at"
    )))
    .bind(user.id)
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(Json(json!({
        "papers": papers.iter().map(Paper::json).collect::<Vec<_>>(),
        "limit": MAX_PAPERS,
        "templates": TEMPLATES.iter().map(|(id, name, _)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "decks": DECKS.iter().map(|(id, name, ..)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewPaper {
    pub title: String,
    /// The skeleton to start from: article, acm or ieee for a paper, beamer or marp
    /// for slides.
    pub template: Option<String>,
    /// The folder for a skeleton; the first free of paper, paper-2… (slides, slides-2…
    /// for slides) when absent.
    pub folder: Option<String>,
    /// A file already in the project to build or draw, instead of a skeleton: a .tex
    /// file for a paper, a .tex (Beamer) or .md (Marp) file for slides.
    pub main: Option<String>,
    /// The main file's text in place of the skeleton's, as a chat's suggestion wrote
    /// it. Only with a template.
    #[serde(default)]
    pub text: Option<String>,
    /// The text of `refs.bib` in place of the skeleton's. Only with a paper's template.
    #[serde(default)]
    pub references: Option<String>,
}

/// What the start route takes: a paper's or slides' start, and which of the two.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartInput {
    title: String,
    /// paper (the default) or slides.
    kind: Option<String>,
    template: Option<String>,
    folder: Option<String>,
    main: Option<String>,
    text: Option<String>,
    references: Option<String>,
}

/// Starts a paper: from a skeleton, as one commit on main by the person, or from a
/// `.tex` file already in the project. Slides start with `create_as`.
pub async fn create(
    pool: &PgPool,
    user: &Identity,
    project: Uuid,
    body: NewPaper,
) -> Result<Paper, ApiError> {
    create_as(pool, user, project, false, body).await
}

/// Starts a paper, or slides when `slides` is set: from a skeleton, as one commit on
/// main by the person, or from a file already in the project.
pub async fn create_as(
    pool: &PgPool,
    user: &Identity,
    project: Uuid,
    slides: bool,
    body: NewPaper,
) -> Result<Paper, ApiError> {
    visible(pool, user.id, project).await?;
    let title = clean_title(&body.title)?;
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_papers WHERE project_id = $1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    if count >= MAX_PAPERS {
        return Err(ApiError::conflict(
            "A project may have up to 10 papers and slides together. Remove one from the list first",
        ));
    }
    let text = given(body.text.as_deref(), "The paper's text")?;
    let references = given(body.references.as_deref(), "The references")?;
    if body.main.is_some() && (text.is_some() || references.is_some()) {
        return Err(ApiError::bad(
            "A file already in the project keeps its own text. Start from a template to give the text",
        ));
    }
    if references.is_some() && slides {
        return Err(ApiError::bad("Slides have no refs.bib to fill"));
    }
    let id = Uuid::new_v4();
    let (folder, main_file, template, format) = match (&body.template, &body.main) {
        (Some(_), Some(_)) | (None, None) => {
            return Err(ApiError::bad(if slides {
                "Start from a template, or choose a .tex or .md file in the project"
            } else {
                "Start from a template, or choose a .tex file in the project"
            }))
        }
        (None, Some(main)) => {
            let path = write::normalize(main)?;
            let format = match (slides, write::extension(&path).as_str()) {
                (false, "tex") => None,
                (true, "tex") => Some("beamer".to_owned()),
                (true, "md") => Some("marp".to_owned()),
                (false, _) => {
                    return Err(ApiError::bad("Choose a .tex file as the paper's main file"))
                }
                (true, _) => {
                    return Err(ApiError::bad(
                        "Choose a .tex file (Beamer) or a .md file (Marp) for the slides",
                    ))
                }
            };
            let mut db = pool.acquire().await?;
            let server = Repo::load(&mut db, project).await?;
            drop(db);
            let Some(main) = server.main.clone() else {
                return Err(ApiError::bad("The project has no code yet"));
            };
            let found = server.entries(&main, &[&path]).await?;
            if !found.iter().any(|e| e.path == path && e.is_file()) {
                return Err(ApiError::bad("That file is not in the project's code"));
            }
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
            (folder.to_owned(), name.to_owned(), None, format)
        }
        (Some(template), None) if !slides => {
            let (_, name, skeleton) = TEMPLATES
                .iter()
                .find(|(t, ..)| t == template)
                .ok_or_else(|| ApiError::bad("Choose the article, ACM or IEEE template"))?;
            let skeleton = Skeleton {
                what: "paper",
                default_folder: DEFAULT_FOLDER,
                name,
                files: vec![
                    ("main.tex", text.unwrap_or(skeleton).as_bytes()),
                    ("refs.bib", references.unwrap_or(REFERENCES).as_bytes()),
                ],
            };
            let folder = start_from(
                pool,
                user,
                project,
                id,
                &title,
                body.folder.as_deref(),
                &skeleton,
            )
            .await?;
            (folder, "main.tex".to_owned(), Some(template.clone()), None)
        }
        (Some(template), None) => {
            let (_, name, main, skeleton) = DECKS
                .iter()
                .find(|(t, ..)| t == template)
                .ok_or_else(|| ApiError::bad("Choose the Beamer or the Marp template"))?;
            let mut files = vec![(*main, text.unwrap_or(skeleton).as_bytes())];
            if template == "marp" {
                files.push(MARP_FIGURE);
            }
            let skeleton = Skeleton {
                what: "slides",
                default_folder: SLIDES_FOLDER,
                name,
                files,
            };
            let folder = start_from(
                pool,
                user,
                project,
                id,
                &title,
                body.folder.as_deref(),
                &skeleton,
            )
            .await?;
            (
                folder,
                (*main).to_owned(),
                Some(template.clone()),
                Some(template.clone()),
            )
        }
    };
    let inserted = sqlx::query(
        "INSERT INTO project_papers (id, project_id, kind, format, title, folder, main_file, template, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (project_id, folder, main_file) DO NOTHING",
    )
    .bind(id)
    .bind(project)
    .bind(if slides { "slides" } else { "paper" })
    .bind(&format)
    .bind(&title)
    .bind(&folder)
    .bind(&main_file)
    .bind(&template)
    .bind(user.id)
    .execute(pool)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError::conflict(
            "That file is already a paper or slides in this project",
        ));
    }
    paper_of(pool, user.id, project, id).await
}

/// What a new paper or deck starts from: what it is ("paper" or "slides"), the folder
/// tried first, the skeleton's name, and its files by name in the folder.
struct Skeleton<'a> {
    what: &'a str,
    default_folder: &'a str,
    name: &'a str,
    files: Vec<(&'a str, &'a [u8])>,
}

/// Writes a skeleton into a free folder as one commit on main, retrying when someone
/// else saved at the same moment. Returns the folder.
async fn start_from(
    pool: &PgPool,
    user: &Identity,
    project: Uuid,
    paper: Uuid,
    title: &str,
    folder: Option<&str>,
    skeleton: &Skeleton<'_>,
) -> Result<String, ApiError> {
    let named = match folder {
        Some(folder) => Some(write::normalize_folder(folder)?),
        None => None,
    };
    for _ in 0..3 {
        let mut db = pool.acquire().await?;
        let server = Repo::load(&mut db, project).await?;
        drop(db);
        let taken = |entries: &[write::Entry], folder: &str| {
            entries
                .iter()
                .any(|e| e.path == folder || e.path.starts_with(&format!("{folder}/")))
        };
        let all = match &server.main {
            Some(main) => server.files_under(main, "").await?,
            None => Vec::new(),
        };
        let folder = match &named {
            Some(folder) if folder.is_empty() => {
                return Err(ApiError::bad(format!(
                    "Name a folder for the {}",
                    skeleton.what
                )));
            }
            Some(folder) if taken(&all, folder) => {
                return Err(ApiError::conflict(format!(
                    "{folder}/ already has files. Choose another folder, or start from a file already in it"
                )));
            }
            Some(folder) => folder.clone(),
            None => (1..100)
                .map(|n| match n {
                    1 => skeleton.default_folder.to_owned(),
                    n => format!("{}-{n}", skeleton.default_folder),
                })
                .find(|f| !taken(&all, f))
                .ok_or_else(|| {
                    ApiError::conflict(format!("Name a folder for the {}", skeleton.what))
                })?,
        };
        let edits: Vec<Edit> = skeleton
            .files
            .iter()
            .map(|(name, bytes)| Edit {
                path: join(&folder, name),
                content: Some(bytes.to_vec()),
            })
            .collect();
        let message = with_trailer(
            &format!(
                "Start the {} “{title}” from {}",
                skeleton.what, skeleton.name
            ),
            paper,
        );
        match write::commit(
            pool,
            project,
            user.id,
            server.main.as_deref(),
            &edits,
            &code::author(user),
            &message,
        )
        .await?
        {
            Written::Moved { .. } | Written::Unchanged { .. } => return Ok(folder),
            Written::Stale => continue,
        }
    }
    Err(ApiError::conflict(
        "Others kept saving at the same moment. Try again",
    ))
}

async fn start(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<Uuid>,
    Json(body): Json<StartInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let slides = match body.kind.as_deref() {
        None | Some("paper") => false,
        Some("slides") => true,
        Some(_) => return Err(ApiError::bad("Start a paper or slides")),
    };
    let body = NewPaper {
        title: body.title,
        template: body.template,
        folder: body.folder,
        main: body.main,
        text: body.text,
        references: body.references,
    };
    let paper = create_as(&s.store.pool, &user, project, slides, body).await?;
    Ok((StatusCode::CREATED, Json(json!({"paper": paper.json()}))))
}

/// What a file of the paper is to the editor.
fn file_kind(path: &str) -> &'static str {
    match write::extension(path).as_str() {
        "tex" | "bib" | "sty" | "cls" | "bst" | "txt" | "md" | "markdown" | "csv" | "dat"
        | "tikz" | "bbx" | "cbx" | "ltx" | "def" | "cfg" | "css" => "text",
        _ if write::is_figure(path) => "figure",
        _ => "other",
    }
}

/// Main as stored, with its commit count.
async fn main_of(pool: &PgPool, project: Uuid) -> Result<Option<(String, i64)>, ApiError> {
    repo::head(&mut *pool.acquire().await?, project).await
}

/// The paper with its files on main, and its state for person `user`.
async fn read(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let mut db = pool.acquire().await?;
    let server = Repo::load(&mut db, project).await?;
    drop(db);
    let files: Vec<Value> = match &server.main {
        Some(main) => server
            .files_under(main, &paper.folder)
            .await?
            .iter()
            .filter(|e| e.is_file())
            .take(2000)
            .map(|e| json!({"path": e.path, "size": e.size, "kind": file_kind(&e.path)}))
            .collect(),
        None => Vec::new(),
    };
    let mut out = paper_state(&s, &user, &paper).await?;
    out["files"] = json!(files);
    out["filesAt"] = json!(server.main);
    Ok(Json(out))
}

/// What the Paper tab polls: main, the person's drafts, others' unsaved files, the
/// person's build and the PDF of main. It never loads the code.
pub async fn paper_state(s: &AppState, user: &Identity, paper: &Paper) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let main = main_of(pool, paper.project_id).await?;
    let drafts: Vec<(String, String, DateTime<Utc>, i64)> = sqlx::query_as(
        "SELECT path, base, updated_at, OCTET_LENGTH(content)::BIGINT FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 ORDER BY path",
    )
    .bind(paper.id)
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    let others: Vec<(String, Uuid, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT d.path, d.owner_id, COALESCE(NULLIF(u.display_name, ''), u.username), d.updated_at
         FROM paper_drafts d JOIN users u ON u.id = d.owner_id
         WHERE d.paper_id = $1 AND d.owner_id <> $2 ORDER BY d.updated_at DESC LIMIT 200",
    )
    .bind(paper.id)
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    // Everyone else with unsaved text in the paper, which removing it would delete.
    let people: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT u.id, COALESCE(NULLIF(u.display_name, ''), u.username) FROM users u
         WHERE u.id IN (SELECT owner_id FROM paper_drafts WHERE paper_id = $1 AND owner_id <> $2)
         ORDER BY 2",
    )
    .bind(paper.id)
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    let mut build = build::state_json(s, user, paper).await?;
    if paper.is_marp() {
        build["build"] = Value::Null;
        build["canBuild"] = json!({"ok": false, "reason": MARP_NO_BUILD});
    }
    Ok(json!({
        "paper": paper.json(),
        "main": main.map(|(sha, commits)| json!({"sha": sha, "commits": commits})),
        "drafts": drafts.iter().map(|(path, base, at, bytes)| json!({"path": path, "base": base, "updatedAt": at, "bytes": bytes})).collect::<Vec<_>>(),
        "others": others.iter().map(|(path, id, name, at)| json!({"path": path, "person": {"id": id, "name": name}, "updatedAt": at})).collect::<Vec<_>>(),
        "othersPeople": people.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "build": build["build"],
        "mainPdf": build["mainPdf"],
        "canBuild": build["canBuild"],
    }))
}

/// Why Marp slides are not built.
const MARP_NO_BUILD: &str =
    "Marp slides are drawn in your browser as you write, so there is nothing to build.";

/// Build, for papers and Beamer slides; Marp slides have nothing to build.
async fn start_build(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    if paper_of(&s.store.pool, user.id, project, id)
        .await?
        .is_marp()
    {
        return Err(ApiError::bad(MARP_NO_BUILD));
    }
    build::start_route(State(s), headers, Path((project, id))).await
}

async fn state_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let paper = paper_of(&s.store.pool, user.id, project, id).await?;
    Ok(Json(paper_state(&s, &user, &paper).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    title: String,
}

async fn rename(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(body): Json<Rename>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    paper_of(pool, user.id, project, id).await?;
    let title = clean_title(&body.title)?;
    sqlx::query("UPDATE project_papers SET title = $2, updated_at = NOW() WHERE id = $1")
        .bind(id)
        .bind(&title)
        .execute(pool)
        .await?;
    let paper = paper_of(pool, user.id, project, id).await?;
    Ok(Json(json!({"paper": paper.json()})))
}

#[derive(Deserialize)]
struct RemoveQuery {
    /// How many other people the person was told have unsaved drafts in the paper.
    others: Option<i64>,
}

/// The error code of a removal refused because others' unsaved drafts changed since
/// the person was asked.
pub const OTHERS_DRAFTS: &str = "others_drafts";

/// "Ana", "Ana and Ben", "Ana, Ben and Cat".
fn names_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Takes the paper off the project's list. Its files stay in the code; its drafts,
/// builds and comments go with it. Others' drafts are not in the code, so the person
/// is told whose go, and the removal holds only for the number they were told.
async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<RemoveQuery>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    paper_of(pool, user.id, project, id).await?;
    let mut tx = pool.begin().await?;
    // A draft written meanwhile waits for this, so the count holds until the paper goes.
    sqlx::query("SELECT id FROM project_papers WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(u.display_name, ''), u.username) FROM users u
         WHERE u.id IN (SELECT owner_id FROM paper_drafts WHERE paper_id = $1 AND owner_id <> $2)
         ORDER BY 1",
    )
    .bind(id)
    .bind(user.id)
    .fetch_all(&mut *tx)
    .await?;
    if q.others != Some(names.len() as i64) {
        let message = if names.is_empty() {
            "No one else has unsaved changes in it now. Remove it again to confirm".to_owned()
        } else {
            format!(
                "{} {} unsaved changes in it, which removing it deletes. Remove it again to delete them too",
                names_list(&names),
                if names.len() == 1 { "has" } else { "have" }
            )
        };
        return Err(ApiError::conflict(message).with_code(OTHERS_DRAFTS));
    }
    sqlx::query("DELETE FROM project_papers WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

/// A text as the editor takes it: None when the bytes are not UTF-8 or hold a NUL.
fn as_text(bytes: Vec<u8>) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// One file of the paper: on main, and the person's draft of it with the text it
/// began from when main has moved since.
async fn file(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let path = write::within(&paper.folder, &q.path)?;
    let draft: Option<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT content, base, updated_at FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3",
    )
    .bind(id)
    .bind(user.id)
    .bind(&path)
    .fetch_optional(pool)
    .await?;
    let mut db = pool.acquire().await?;
    let server = Repo::load(&mut db, project).await?;
    drop(db);
    let main = match &server.main {
        Some(sha) => {
            let found = server.entries(sha, &[&path]).await?;
            let entry = found.into_iter().find(|e| e.path == path && e.is_file());
            match entry {
                None => json!({"sha": sha, "exists": false}),
                Some(e) if e.size.unwrap_or(0) > write::MAX_TEXT as i64 => {
                    json!({"sha": sha, "exists": true, "size": e.size, "tooLarge": true})
                }
                Some(e) => {
                    let bytes = server.read_file(sha, &path).await?.unwrap_or_default();
                    let text = as_text(bytes);
                    json!({"sha": sha, "exists": true, "size": e.size, "binary": text.is_none(), "content": text})
                }
            }
        }
        None => json!(null),
    };
    let base = match &draft {
        Some((_, base, _)) if server.main.as_deref() != Some(base.as_str()) => {
            let text = server.read_file(base, &path).await?.and_then(as_text);
            json!({"sha": base, "content": text})
        }
        _ => Value::Null,
    };
    Ok(Json(json!({
        "path": path,
        "kind": file_kind(&path),
        "main": main,
        "draft": draft.map(|(content, base, at)| json!({"content": content, "base": base, "updatedAt": at})),
        "base": base,
    })))
}

/// The most files one read of several returns.
const MAX_FILES_AT_ONCE: usize = 30;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesInput {
    paths: Vec<String>,
}

/// Several text files of the paper from the same revision of main, each with the
/// person's draft of it, as the outline reads them: the project's code is loaded
/// once for all of them rather than once a file.
async fn files(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(body): Json<FilesInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    if body.paths.len() > MAX_FILES_AT_ONCE {
        return Err(ApiError::bad(format!(
            "Ask for at most {MAX_FILES_AT_ONCE} files at once"
        )));
    }
    let mut paths: Vec<String> = vec![];
    for path in &body.paths {
        let path = write::within(&paper.folder, path)?;
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let drafts: Vec<(String, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT path, content, base, updated_at FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = ANY($3)",
    )
    .bind(id)
    .bind(user.id)
    .bind(&paths)
    .fetch_all(pool)
    .await?;
    let mut db = pool.acquire().await?;
    let server = Repo::load(&mut db, project).await?;
    drop(db);
    let wanted: Vec<&str> = paths.iter().map(String::as_str).collect();
    let found = match &server.main {
        Some(sha) => server.entries(sha, &wanted).await?,
        None => vec![],
    };
    let mut out = vec![];
    for path in &paths {
        let main = match &server.main {
            Some(sha) => match found.iter().find(|e| &e.path == path && e.is_file()) {
                None => json!({"sha": sha, "exists": false}),
                Some(e) if e.size.unwrap_or(0) > write::MAX_TEXT as i64 => {
                    json!({"sha": sha, "exists": true, "size": e.size, "tooLarge": true})
                }
                Some(e) => {
                    let text = as_text(server.read_file(sha, path).await?.unwrap_or_default());
                    json!({"sha": sha, "exists": true, "size": e.size, "binary": text.is_none(), "content": text})
                }
            },
            None => Value::Null,
        };
        let draft = drafts.iter().find(|d| &d.0 == path).map(
            |(_, content, base, at)| json!({"content": content, "base": base, "updatedAt": at}),
        );
        out.push(json!({"path": path, "kind": file_kind(path), "main": main, "draft": draft, "base": null}));
    }
    Ok(Json(json!({"files": out})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftInput {
    path: String,
    /// Main when the person began this text.
    base: String,
    content: String,
    /// The stored draft this text was typed over (its `updatedAt`), or none.
    #[serde(default)]
    revision: Option<DateTime<Utc>>,
}

/// The error code of a draft write refused because a newer draft is stored.
pub const DRAFT_CHANGED: &str = "draft_changed";

/// Keeps the person's unsaved text of one file.
async fn put_draft(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(body): Json<DraftInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let (path, at) = keep_draft_after(
        pool,
        &paper,
        user.id,
        &body.path,
        &body.base,
        &body.content,
        body.revision,
    )
    .await?;
    Ok(Json(
        json!({"draft": {"path": path, "base": body.base, "updatedAt": at}}),
    ))
}

/// Stores a draft after checking its path, size and base. Returns the path made plain.
pub async fn keep_draft(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
    path: &str,
    base: &str,
    content: &str,
) -> Result<String, ApiError> {
    Ok(store_draft(pool, paper, owner, path, base, content, None)
        .await?
        .0)
}

/// As `keep_draft`, for text typed over the stored draft of `after` (None when there
/// was none). A newer draft stored since, from another tab or a write that arrived
/// late, is never replaced by older text: the write is refused. Returns the path made
/// plain and the stored draft's new revision.
pub async fn keep_draft_after(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
    path: &str,
    base: &str,
    content: &str,
    after: Option<DateTime<Utc>>,
) -> Result<(String, DateTime<Utc>), ApiError> {
    store_draft(pool, paper, owner, path, base, content, Some(after)).await
}

async fn store_draft(
    pool: &PgPool,
    paper: &Paper,
    owner: Uuid,
    path: &str,
    base: &str,
    content: &str,
    after: Option<Option<DateTime<Utc>>>,
) -> Result<(String, DateTime<Utc>), ApiError> {
    let path = write::within(&paper.folder, path)?;
    if file_kind(&path) == "figure" {
        return Err(ApiError::bad("Figures are uploaded, not written"));
    }
    if content.len() > write::MAX_TEXT || content.contains('\0') {
        return Err(ApiError::bad("A text file may be up to 500,000 bytes"));
    }
    code::history::check_sha(base)?;
    if base.len() != 40 {
        return Err(ApiError::bad("That is not a commit"));
    }
    let mut db = pool.acquire().await?;
    let known = repo::commits_at(&mut db, paper.project_id, base)
        .await?
        .is_some()
        || repo::head(&mut db, paper.project_id)
            .await?
            .is_some_and(|(main, _)| main == base);
    drop(db);
    if !known {
        return Err(ApiError::bad("That commit was never the project's main"));
    }
    let mut tx = pool.begin().await?;
    // One person's drafts change one at a time, so the count holds.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('paper-drafts:' || $1::text || $2::text))")
        .bind(paper.id)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path <> $3",
    )
    .bind(paper.id)
    .bind(owner)
    .bind(&path)
    .fetch_one(&mut *tx)
    .await?;
    if count >= MAX_DRAFTS {
        return Err(ApiError::conflict(
            "You have unsaved changes in 100 files of this paper. Save them first",
        ));
    }
    if let Some(after) = after {
        let stored: Option<DateTime<Utc>> = sqlx::query_scalar(
            "SELECT updated_at FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3",
        )
        .bind(paper.id)
        .bind(owner)
        .bind(&path)
        .fetch_optional(&mut *tx)
        .await?;
        if stored.is_some() && stored != after {
            return Err(stale_draft(&path));
        }
    }
    // Each write moves the revision on, even two in the same instant.
    let at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO paper_drafts (paper_id, owner_id, path, base, content, updated_at) VALUES ($1,$2,$3,$4,$5,NOW())
         ON CONFLICT (paper_id, owner_id, path) DO UPDATE SET base = $4, content = $5,
             updated_at = GREATEST(clock_timestamp(), paper_drafts.updated_at + INTERVAL '1 microsecond')
         RETURNING updated_at",
    )
    .bind(paper.id)
    .bind(owner)
    .bind(&path)
    .bind(base)
    .bind(content)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((path, at))
}

fn stale_draft(path: &str) -> ApiError {
    ApiError::conflict(format!(
        "Your unsaved text of {path} changed in another tab or window since this text began"
    ))
    .with_code(DRAFT_CHANGED)
}

#[derive(Deserialize)]
struct DiscardQuery {
    path: String,
    /// The stored draft the person saw; a newer one is not dropped.
    revision: Option<DateTime<Utc>>,
}

/// Drops the person's unsaved text of one file.
async fn discard_draft(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<DiscardQuery>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let path = write::within(&paper.folder, &q.path)?;
    let gone = sqlx::query(
        "DELETE FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3
             AND ($4::timestamptz IS NULL OR updated_at = $4)",
    )
    .bind(id)
    .bind(user.id)
    .bind(&path)
    .bind(q.revision)
    .execute(pool)
    .await?
    .rows_affected();
    if gone == 0 && q.revision.is_some() {
        let stored: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3)",
        )
        .bind(id)
        .bind(user.id)
        .bind(&path)
        .fetch_one(pool)
        .await?;
        if stored {
            return Err(stale_draft(&path));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveInput {
    pub message: Option<String>,
    /// The files to save; every file with a draft when absent.
    pub paths: Option<Vec<String>>,
    /// For a file that clashed: "mine" saves the person's text over the other, and
    /// "theirs" drops it for what was saved.
    #[serde(default)]
    pub choices: BTreeMap<String, String>,
    /// With choices: main as the clash showed it, and each chosen file's draft
    /// revision then. A choice made on what has moved since is asked again.
    pub main: Option<String>,
    #[serde(default)]
    pub revisions: BTreeMap<String, DateTime<Utc>>,
}

/// One draft as Save reads it.
#[derive(FromRow)]
struct Draft {
    path: String,
    base: String,
    content: String,
    updated_at: DateTime<Utc>,
}

/// A message for these files when the person gives none.
fn default_message(added: &[&str], changed: &[&str]) -> String {
    let all: Vec<&str> = added.iter().chain(changed).copied().collect();
    let verb = if changed.is_empty() { "Add" } else { "Update" };
    match all.as_slice() {
        [] => "Save the paper".into(),
        [one] => format!("{verb} {one}"),
        [first, rest @ ..] => format!(
            "{verb} {first} and {} more file{}",
            rest.len(),
            if rest.len() == 1 { "" } else { "s" }
        ),
    }
}

/// Who saved changes to `path` on main since `base`.
async fn changed_by(server: &Repo, base: &str, path: &str) -> Result<Vec<String>, ApiError> {
    let out = server
        .git_env(
            &["log", "--format=%an", &format!("{base}..main"), "--", path],
            &[("GIT_LITERAL_PATHSPECS", "1")],
        )
        .await?;
    let mut names: Vec<String> = Vec::new();
    for name in out.text().lines().map(str::trim).filter(|n| !n.is_empty()) {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// True when a line of `text` is a merge's conflict marker.
fn has_markers(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
}

/// Save: commits the person's drafts on main as them. When main moved since a draft
/// began, each file is combined with what was saved since; a file whose changes clash
/// is not saved, and the answer carries both versions for the person to choose.
pub async fn save_drafts(
    pool: &PgPool,
    user: &Identity,
    paper: &Paper,
    input: SaveInput,
) -> Result<Value, ApiError> {
    let message = clean_message(input.message.as_deref())?;
    let wanted: Option<Vec<String>> = match &input.paths {
        Some(paths) => Some(
            paths
                .iter()
                .map(|p| write::within(&paper.folder, p))
                .collect::<Result<_, _>>()?,
        ),
        None => None,
    };
    for (path, choice) in &input.choices {
        write::within(&paper.folder, path)?;
        if choice != "mine" && choice != "theirs" {
            return Err(ApiError::bad(
                "Choose mine or theirs for a file that clashed",
            ));
        }
    }
    for _ in 0..3 {
        let drafts: Vec<Draft> = sqlx::query_as(
            "SELECT path, base, content, updated_at FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 ORDER BY path",
        )
        .bind(paper.id)
        .bind(user.id)
        .fetch_all(pool)
        .await?;
        let drafts: Vec<Draft> = drafts
            .into_iter()
            .filter(|d| wanted.as_ref().is_none_or(|w| w.contains(&d.path)))
            .collect();
        if drafts.is_empty() {
            return Ok(json!({"state": "unchanged"}));
        }
        let mut db = pool.acquire().await?;
        let server = Repo::load(&mut db, paper.project_id).await?;
        drop(db);
        let Some(main) = server.main.clone() else {
            return Err(ApiError::bad("The project has no code yet"));
        };
        let mut edits = Vec::new();
        let mut conflicts = Vec::new();
        let mut settled = Vec::new();
        let (mut added, mut changed) = (Vec::new(), Vec::new());
        for draft in &drafts {
            let chosen = input.choices.get(&draft.path).map(String::as_str);
            // A choice holds only for the main and the text the person was shown.
            let shown = input.main.as_deref() == Some(main.as_str())
                && input.revisions.get(&draft.path) == Some(&draft.updated_at);
            let choice = chosen.filter(|_| shown);
            let ask_again = chosen.is_some() && !shown;
            if choice == Some("theirs") {
                settled.push(draft);
                continue;
            }
            if has_markers(&draft.content) {
                return Err(ApiError::bad(format!(
                    "{} still has <<<<<<< and >>>>>>> lines from combining. Keep the text you want and remove them, then save",
                    draft.path
                )));
            }
            let theirs = server.read_file(&main, &draft.path).await?;
            let text = if draft.base == main || choice == Some("mine") {
                draft.content.clone()
            } else {
                let base_bytes = server.read_file(&draft.base, &draft.path).await?;
                if base_bytes == theirs || theirs.as_deref() == Some(draft.content.as_bytes()) {
                    // Nobody else changed the file since, or they saved the same text.
                    draft.content.clone()
                } else {
                    let removed = base_bytes.is_some() && theirs.is_none();
                    let base_text = match base_bytes {
                        None => Some(String::new()),
                        Some(bytes) => as_text(bytes),
                    };
                    let their_text = theirs.clone().and_then(as_text);
                    let by = changed_by(&server, &draft.base, &draft.path).await?;
                    match (removed, base_text, their_text) {
                        (false, Some(base), Some(their)) => {
                            let (merged, clash) = server
                                .merge_text(
                                    &draft.content,
                                    &base,
                                    &their,
                                    ("your version", "saved version"),
                                )
                                .await?;
                            if clash {
                                conflicts.push(json!({
                                    "path": draft.path, "mine": draft.content, "theirs": their,
                                    "merged": merged, "removed": false, "by": by,
                                    "revision": draft.updated_at,
                                }));
                                continue;
                            }
                            merged
                        }
                        (removed, _, their) => {
                            conflicts.push(json!({
                                "path": draft.path, "mine": draft.content, "theirs": their,
                                "merged": null, "removed": removed, "by": by,
                                "revision": draft.updated_at,
                            }));
                            continue;
                        }
                    }
                }
            };
            if ask_again {
                let their_text = theirs.clone().and_then(as_text);
                conflicts.push(json!({
                    "path": draft.path, "mine": draft.content,
                    "merged": if their_text.as_deref() == Some(text.as_str()) { Value::Null } else { json!(text) },
                    "removed": theirs.is_none() && server.read_file(&draft.base, &draft.path).await?.is_some(),
                    "theirs": their_text,
                    "by": changed_by(&server, &draft.base, &draft.path).await?,
                    "revision": draft.updated_at,
                }));
                continue;
            }
            settled.push(draft);
            if theirs.as_deref() != Some(text.as_bytes()) {
                if theirs.is_some() {
                    changed.push(draft.path.as_str());
                } else {
                    added.push(draft.path.as_str());
                }
                edits.push(Edit {
                    path: draft.path.clone(),
                    content: Some(text.into_bytes()),
                });
            }
        }
        if !conflicts.is_empty() {
            return Ok(json!({"state": "conflict", "main": main, "conflicts": conflicts}));
        }
        let message = message
            .clone()
            .unwrap_or_else(|| default_message(&added, &changed));
        let result = if edits.is_empty() {
            Written::Unchanged {
                main: Some(main.clone()),
            }
        } else {
            write::commit(
                pool,
                paper.project_id,
                user.id,
                Some(&main),
                &edits,
                &code::author(user),
                &with_trailer(&message, paper.id),
            )
            .await?
        };
        let now = match result {
            Written::Stale => continue,
            Written::Moved { main, .. } => main,
            Written::Unchanged { main } => main.unwrap_or_default(),
        };
        // A draft typed into while saving stays, still from the main it began on: its
        // text has not taken in what this save combined from others, so the next Save
        // combines it again rather than writing over that.
        for draft in &settled {
            sqlx::query("DELETE FROM paper_drafts WHERE paper_id = $1 AND owner_id = $2 AND path = $3 AND updated_at = $4")
                .bind(paper.id)
                .bind(user.id)
                .bind(&draft.path)
                .bind(draft.updated_at)
                .execute(pool)
                .await?;
        }
        let saved: Vec<&str> = edits.iter().map(|e| e.path.as_str()).collect();
        return Ok(json!({
            "state": if saved.is_empty() { "unchanged" } else { "saved" },
            "main": now,
            "saved": saved,
            "message": message,
        }));
    }
    Err(ApiError::conflict(
        "Others kept saving at the same moment. Try again",
    ))
}

async fn save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    body: Option<Json<SaveInput>>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let input = body.map(|Json(b)| b).unwrap_or_default();
    Ok(Json(save_drafts(pool, &user, &paper, input).await?))
}

/// Whether `bytes` look like the kind of figure `path` names.
fn looks_like(path: &str, bytes: &[u8]) -> bool {
    match write::extension(path).as_str() {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "pdf" => bytes.starts_with(b"%PDF-"),
        "svg" => {
            let head =
                String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_ascii_lowercase();
            head.contains("<svg")
        }
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// Puts a figure in the paper's folder as one commit on main by the person.
pub async fn add_figure(
    pool: &PgPool,
    user: &Identity,
    paper: &Paper,
    path: &str,
    bytes: Vec<u8>,
) -> Result<Value, ApiError> {
    let path = write::within(&paper.folder, path)?;
    // LaTeX places PNG, JPEG and PDF. An SVG or EPS would need a converter run from
    // inside TeX, which a build never allows. A Marp deck is drawn by the browser,
    // which shows PNG, JPEG, GIF, WebP and SVG as they are, and no PDF.
    let marp = paper.format.as_deref() == Some("marp");
    let extension = write::extension(&path);
    match extension.as_str() {
        "eps" => {
            return Err(ApiError::bad(
                "An EPS figure cannot be built here. Save it as a PDF and add that.",
            ))
        }
        "pdf" if marp => {
            return Err(ApiError::bad(
                "A slide cannot show a PDF. Save the figure as a PNG or SVG and add that.",
            ))
        }
        "svg" if !marp => {
            return Err(ApiError::bad(
                "LaTeX cannot place an SVG figure. Save it as a PDF and add that.",
            ))
        }
        "gif" | "webp" if !marp => {
            return Err(ApiError::bad(format!(
                "LaTeX cannot place a {} figure. Save it as a PNG and add that.",
                if extension == "gif" { "GIF" } else { "WebP" }
            )))
        }
        _ if !write::is_figure(&path) => {
            return Err(ApiError::bad(if marp {
                "A figure is a PNG, JPEG, GIF, WebP or SVG file"
            } else {
                "A figure is a PNG, JPEG or PDF file"
            }))
        }
        _ => {}
    }
    write::check_size(&path, bytes.len())?;
    if !looks_like(&path, &bytes) {
        return Err(ApiError::bad(format!(
            "This file is not a {} image",
            if extension == "webp" {
                "WebP".to_owned()
            } else {
                extension.to_ascii_uppercase()
            }
        )));
    }
    let edits = [Edit {
        path: path.clone(),
        content: Some(bytes),
    }];
    for _ in 0..3 {
        let main = main_of(pool, paper.project_id).await?.map(|(sha, _)| sha);
        let message = with_trailer(&format!("Add the figure {path}"), paper.id);
        match write::commit(
            pool,
            paper.project_id,
            user.id,
            main.as_deref(),
            &edits,
            &code::author(user),
            &message,
        )
        .await?
        {
            Written::Moved { main, .. } => return Ok(json!({"path": path, "main": main})),
            Written::Unchanged { main } => return Ok(json!({"path": path, "main": main})),
            Written::Stale => continue,
        }
    }
    Err(ApiError::conflict(
        "Others kept saving at the same moment. Try again",
    ))
}

/// The images a deck may show, by extension, with the type each is served as.
const IMAGE_TYPES: [(&str, &str); 6] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("svg", "image/svg+xml"),
];

/// GET …/figures?path=: an image in the paper's folder as it is on main, for Marp
/// slides drawn in the browser. Served as a download with the hardening of other
/// stored files, so it is never a page of Chat's own: the Paper tab reads its bytes.
async fn figure(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PathQuery>,
) -> Result<Response, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let path = write::within(&paper.folder, &q.path)?;
    let extension = write::extension(&path);
    let Some((_, content_type)) = IMAGE_TYPES.iter().find(|(e, _)| *e == extension) else {
        return Err(ApiError::bad(
            "Only images are shown: PNG, JPEG, GIF, WebP or SVG",
        ));
    };
    let mut db = pool.acquire().await?;
    let server = Repo::load(&mut db, project).await?;
    drop(db);
    let main = server.main.clone().ok_or_else(ApiError::not_found)?;
    let entry = server
        .entries(&main, &[&path])
        .await?
        .into_iter()
        .find(|e| e.path == path && e.is_file())
        .ok_or_else(ApiError::not_found)?;
    if entry.size.unwrap_or(0) > write::MAX_FIGURE as i64 {
        return Err(ApiError::bad("This image is larger than 10 MB"));
    }
    let bytes = server
        .read_file(&main, &path)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let mut response = Response::new(axum::body::Body::from(bytes));
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"figure.{extension}\""))
            .map_err(|_| ApiError::internal())?,
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        "content-security-policy",
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    Ok(response)
}

async fn upload_figure(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(q): Query<PathQuery>,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let bytes = axum::body::to_bytes(body, write::MAX_FIGURE + 1)
        .await
        .map_err(|_| ApiError::bad("A figure may be up to 10 MB"))?;
    Ok(Json(
        add_figure(pool, &user, &paper, &q.path, bytes.to_vec()).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_save_message_names_the_files() {
        assert_eq!(
            default_message(&[], &["paper/main.tex"]),
            "Update paper/main.tex"
        );
        assert_eq!(
            default_message(&["paper/intro.tex"], &[]),
            "Add paper/intro.tex"
        );
        assert_eq!(
            default_message(&["paper/a.tex"], &["paper/main.tex", "paper/refs.bib"]),
            "Update paper/a.tex and 2 more files"
        );
    }

    #[test]
    fn conflict_markers_are_found_only_at_line_starts() {
        assert!(has_markers(
            "a\n<<<<<<< your version\nb\n=======\nc\n>>>>>>> saved version\n"
        ));
        assert!(!has_markers("text with <<<<<<< inside"));
    }

    #[test]
    fn figures_are_checked_by_their_first_bytes() {
        assert!(looks_like("a.png", b"\x89PNG\r\n\x1a\n...."));
        assert!(!looks_like("a.png", b"<svg>"));
        assert!(looks_like(
            "a.svg",
            b"<?xml version=\"1.0\"?>\n<svg xmlns=\"\">"
        ));
        assert!(looks_like("a.pdf", b"%PDF-1.5"));
        assert!(!looks_like("a.jpg", b"%PDF-1.5"));
    }

    #[test]
    fn each_deck_has_a_title_slide_a_figure_and_a_table() {
        let (_, _, main, beamer) = DECKS[0];
        assert_eq!(main, "main.tex");
        assert!(beamer.starts_with("\\documentclass[aspectratio=169]{beamer}"));
        assert!(beamer.contains("\\titlepage") && beamer.contains("A figure goes here"));
        assert_eq!(beamer.matches("\\begin{frame}").count(), 3);
        assert!(beamer.contains("\\begin{tabular}"));
        let (_, _, main, marp) = DECKS[1];
        assert_eq!(main, "slides.md");
        assert!(marp.starts_with("---\nmarp: true\n") && marp.contains("size: 16:9"));
        assert_eq!(
            marp.matches("\n---\n").count(),
            3,
            "front matter and two breaks"
        );
        assert!(marp.contains(&format!("]({})", MARP_FIGURE.0)));
        assert!(marp.contains("|---|---:|---:|"));
        assert!(looks_like(MARP_FIGURE.0, MARP_FIGURE.1));
    }

    #[test]
    fn every_template_cites_its_sample_entry_once() {
        let key = "lamport1994latex";
        assert!(REFERENCES.contains(&format!("{{{key},")));
        for (_, _, text) in TEMPLATES {
            assert_eq!(text.matches(&format!("\\cite{{{key}}}")).count(), 1);
            assert!(text.contains("\\bibliography{refs}"));
        }
    }
}
