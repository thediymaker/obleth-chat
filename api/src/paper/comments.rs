//! Comments in a paper's margin. A comment sits on words of one file, kept as the
//! words, a little of the text each side of them and the line they were on, so the
//! editor finds them again after the text around them changes, as source checks find
//! their words in a reply. One whose words are gone is listed as on text that has
//! changed, never dropped. Anyone in the project may comment, reply and resolve; only
//! the writer edits or deletes a comment of theirs.

use super::{paper_of, Paper};
use crate::code::write;
use crate::{error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub const MAX_BODY: usize = 2000;
/// Comments in a paper's open threads, replies included.
pub const MAX_OPEN: i64 = 500;
const MAX_QUOTE: usize = 1000;
const MAX_SIDE: usize = 64;

#[derive(FromRow, Debug)]
pub struct Comment {
    pub id: Uuid,
    pub paper_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub path: String,
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
    pub position: i32,
    pub line: i32,
    pub body: String,
    pub made_by: String,
    pub author_id: Option<Uuid>,
    pub author_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub resolved_by: Option<Uuid>,
    pub resolver_name: Option<String>,
    pub resolved_at: Option<DateTime<Utc>>,
}

const COMMENT: &str = "SELECT c.id, c.paper_id, c.parent_id, c.path, c.quote, c.prefix, c.suffix, c.position,
        c.line, c.body, c.made_by, c.author_id, COALESCE(NULLIF(a.display_name, ''), a.username) AS author_name,
        c.created_at, c.edited_at, c.resolved_by, COALESCE(NULLIF(r.display_name, ''), r.username) AS resolver_name,
        c.resolved_at
    FROM paper_comments c LEFT JOIN users a ON a.id = c.author_id LEFT JOIN users r ON r.id = c.resolved_by";

impl Comment {
    pub fn json(&self, viewer: Uuid) -> Value {
        json!({
            "id": self.id,
            "parentId": self.parent_id,
            "path": self.path,
            "quote": self.quote,
            "prefix": self.prefix,
            "suffix": self.suffix,
            "position": self.position,
            "line": self.line,
            "body": self.body,
            "madeBy": self.made_by,
            "author": self.author_id.map(|id| json!({"id": id, "name": self.author_name.clone().unwrap_or_default()})),
            "mine": self.author_id == Some(viewer),
            "createdAt": self.created_at,
            "editedAt": self.edited_at,
            "resolvedBy": self.resolved_by.map(|id| json!({"id": id, "name": self.resolver_name.clone().unwrap_or_default()})),
            "resolvedAt": self.resolved_at,
        })
    }
}

/// Every comment of a paper, oldest first.
pub async fn list(pool: &PgPool, paper: Uuid) -> Result<Vec<Comment>, ApiError> {
    Ok(sqlx::query_as::<_, Comment>(sqlx::AssertSqlSafe(format!(
        "{COMMENT} WHERE c.paper_id = $1 ORDER BY c.created_at, c.id"
    )))
    .bind(paper)
    .fetch_all(pool)
    .await?)
}

async fn one(pool: &PgPool, paper: Uuid, id: Uuid) -> Result<Comment, ApiError> {
    sqlx::query_as::<_, Comment>(sqlx::AssertSqlSafe(format!(
        "{COMMENT} WHERE c.id = $1 AND c.paper_id = $2"
    )))
    .bind(id)
    .bind(paper)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)
}

fn clean_body(body: &str) -> Result<String, ApiError> {
    let body = body.trim();
    if body.is_empty() || body.chars().count() > MAX_BODY || body.contains('\0') {
        return Err(ApiError::bad("Write a comment of up to 2,000 characters"));
    }
    Ok(body.to_owned())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewComment {
    /// The file, for a first comment.
    pub path: Option<String>,
    #[serde(default)]
    pub quote: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub position: i32,
    #[serde(default = "first_line")]
    pub line: i32,
    pub body: String,
    /// The first comment of the thread this replies to.
    pub parent_id: Option<Uuid>,
}
fn first_line() -> i32 {
    1
}

fn short(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// Adds a comment by person `author`: a first comment on words of a file, or a reply.
pub async fn add(
    pool: &PgPool,
    paper: &Paper,
    author: Uuid,
    input: NewComment,
) -> Result<Comment, ApiError> {
    let body = clean_body(&input.body)?;
    let mut tx = pool.begin().await?;
    // Comments on one paper are added one at a time, so the limit holds.
    sqlx::query("SELECT id FROM project_papers WHERE id = $1 FOR NO KEY UPDATE")
        .bind(paper.id)
        .execute(&mut *tx)
        .await?;
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM paper_comments c LEFT JOIN paper_comments t ON t.id = c.parent_id
         WHERE c.paper_id = $1 AND COALESCE(t.resolved_at, c.resolved_at) IS NULL",
    )
    .bind(paper.id)
    .fetch_one(&mut *tx)
    .await?;
    if open >= MAX_OPEN {
        return Err(ApiError::conflict(
            "This paper has 500 open comments. Resolve some first",
        ));
    }
    let id = Uuid::new_v4();
    match input.parent_id {
        Some(parent) => {
            let path: Option<String> = sqlx::query_scalar(
                "SELECT path FROM paper_comments WHERE id = $1 AND paper_id = $2 AND parent_id IS NULL",
            )
            .bind(parent)
            .bind(paper.id)
            .fetch_optional(&mut *tx)
            .await?;
            let path = path.ok_or_else(ApiError::not_found)?;
            sqlx::query(
                "INSERT INTO paper_comments (id, paper_id, parent_id, path, body, author_id) VALUES ($1,$2,$3,$4,$5,$6)",
            )
            .bind(id)
            .bind(paper.id)
            .bind(parent)
            .bind(&path)
            .bind(&body)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            let path = input
                .path
                .as_deref()
                .ok_or_else(|| ApiError::bad("Choose the file the comment is on"))?;
            let path = write::within(&paper.folder, path)?;
            let quote = input.quote.trim();
            if quote.chars().count() > MAX_QUOTE {
                return Err(ApiError::bad("Comment on up to 1,000 characters of text"));
            }
            sqlx::query(
                "INSERT INTO paper_comments (id, paper_id, path, quote, prefix, suffix, position, line, body, author_id)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            )
            .bind(id)
            .bind(paper.id)
            .bind(&path)
            .bind(quote)
            .bind(short(&input.prefix, MAX_SIDE))
            .bind(short(&input.suffix, MAX_SIDE))
            .bind(input.position.clamp(0, 10_000_000))
            .bind(input.line.clamp(1, 1_000_000))
            .bind(&body)
            .bind(author)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    one(pool, paper.id, id).await
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentChange {
    /// New text: only the writer's own comment.
    pub body: Option<String>,
    /// Resolve or reopen a thread, on its first comment: anyone in the project.
    pub resolved: Option<bool>,
}

/// Changes a comment as person `user`.
pub async fn change(
    pool: &PgPool,
    paper: &Paper,
    user: Uuid,
    id: Uuid,
    input: CommentChange,
) -> Result<Comment, ApiError> {
    let comment = one(pool, paper.id, id).await?;
    if let Some(body) = &input.body {
        if comment.author_id != Some(user) {
            return Err(ApiError::denied(
                "Only the person who wrote a comment can change it",
            ));
        }
        let body = clean_body(body)?;
        sqlx::query("UPDATE paper_comments SET body = $2, edited_at = NOW() WHERE id = $1")
            .bind(id)
            .bind(&body)
            .execute(pool)
            .await?;
    }
    if let Some(resolved) = input.resolved {
        if comment.parent_id.is_some() {
            return Err(ApiError::bad("Resolve the thread on its first comment"));
        }
        sqlx::query(if resolved {
            "UPDATE paper_comments SET resolved_by = $2, resolved_at = NOW() WHERE id = $1 AND resolved_at IS NULL"
        } else {
            "UPDATE paper_comments SET resolved_by = NULL, resolved_at = NULL WHERE id = $1 AND $2::uuid IS NOT NULL"
        })
        .bind(id)
        .bind(user)
        .execute(pool)
        .await?;
    }
    one(pool, paper.id, id).await
}

/// Deletes a comment of person `user`'s own, with its replies when it starts a thread.
pub async fn delete(pool: &PgPool, paper: &Paper, user: Uuid, id: Uuid) -> Result<(), ApiError> {
    let comment = one(pool, paper.id, id).await?;
    if comment.author_id != Some(user) {
        return Err(ApiError::denied(
            "Only the person who wrote a comment can delete it",
        ));
    }
    sqlx::query("DELETE FROM paper_comments WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn list_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let comments = list(pool, paper.id).await?;
    Ok(Json(json!({
        "comments": comments.iter().map(|c| c.json(user.id)).collect::<Vec<_>>(),
        "limits": {"body": MAX_BODY, "open": MAX_OPEN},
    })))
}

pub async fn create_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(body): Json<NewComment>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let comment = add(pool, &paper, user.id, body).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"comment": comment.json(user.id)})),
    ))
}

pub async fn update_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id, comment)): Path<(Uuid, Uuid, Uuid)>,
    Json(body): Json<CommentChange>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    let comment = change(pool, &paper, user.id, comment, body).await?;
    Ok(Json(json!({"comment": comment.json(user.id)})))
}

pub async fn remove_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, id, comment)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let paper = paper_of(pool, user.id, project, id).await?;
    delete(pool, &paper, user.id, comment).await?;
    Ok(StatusCode::NO_CONTENT)
}
