//! Projects: what a chat starts with. A project holds instructions, knowledge
//! collections and saved items; every chat in it gets them. The owner can share a
//! project with a group, whose members start their own chats in it and see the items
//! saved there. Each person's chats stay their own.

use crate::paging::Page;
use crate::{auth::Identity, error::ApiError, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, put},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// Projects person $1 may use: their own and those shared with a group they are in.
pub const VISIBLE: &str = "(p.owner_id = $1 OR (p.scope = 'group' AND p.group_id IN (SELECT group_id FROM user_group_members WHERE user_id = $1)))";
const COLORS: [&str; 6] = ["blue", "green", "gold", "rose", "violet", "gray"];
const MAX_PROJECTS: i64 = 200;
const MAX_COLLECTIONS: usize = 8;

/// What a chat in a project starts with.
pub struct Context {
    pub id: Uuid,
    pub name: String,
    pub instructions: String,
    pub collections: Vec<Uuid>,
}

impl Context {
    pub fn prompt(&self) -> String {
        let mut text = format!(
            "# Project: {}\nThis chat is part of the project “{}”.",
            self.name, self.name
        );
        if !self.instructions.trim().is_empty() {
            text.push_str(&format!(
                " Follow the project's instructions:\n\n{}",
                self.instructions.trim()
            ));
        }
        text
    }
}

/// The project a conversation belongs to, if the person may still use it.
pub async fn for_conversation(pool: &PgPool, user: Uuid, conversation: Uuid) -> Option<Context> {
    let (id, name, instructions): (Uuid, String, String) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id, p.name, p.instructions FROM conversations v JOIN projects p ON p.id = v.project_id
         WHERE v.id = $2 AND v.owner_id = $1 AND {VISIBLE}"
    )))
    .bind(user)
    .bind(conversation)
    .fetch_optional(pool)
    .await
    .ok()??;
    let collections =
        sqlx::query_scalar("SELECT collection_id FROM project_collections WHERE project_id = $1")
            .bind(id)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
    Some(Context {
        id,
        name,
        instructions,
        collections,
    })
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/projects", get(list).post(create))
        .route(
            "/api/projects/{id}",
            get(detail).patch(update).delete(remove),
        )
        .route("/api/projects/{id}/collections", put(set_collections))
        .route("/api/projects/{id}/saved/{item}", delete(remove_saved))
        .route(
            "/api/conversations/{id}/project",
            get(conversation_project).put(set_conversation_project),
        )
        .with_state(state)
}

/// A project as `select()` reads it, with what person $1 has in it.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Project {
    id: Uuid,
    name: String,
    description: String,
    instructions: String,
    color: String,
    scope: String,
    group_id: Option<Uuid>,
    group_name: Option<String>,
    mine: bool,
    owner_name: String,
    chats: i64,
    saved: i64,
    updated_at: DateTime<Utc>,
}

/// A knowledge collection a project page lists.
#[derive(Serialize, FromRow)]
struct ProjectCollection {
    id: Uuid,
    name: String,
    documents: i64,
}

/// One of the person's chats a project page lists.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct ProjectChat {
    id: Uuid,
    title: String,
    updated_at: DateTime<Utc>,
}

/// Projects with counts as person $1 sees them; $2 narrows to one project when set.
fn select() -> String {
    format!(
        "SELECT p.id, p.name, p.description, p.instructions, p.color, p.scope, p.group_id, g.name AS group_name,
                p.owner_id = $1 AS mine, u.display_name AS owner_name, p.updated_at,
                (SELECT COUNT(*) FROM conversations v WHERE v.project_id = p.id AND v.owner_id = $1)::bigint AS chats,
                (SELECT COUNT(*) FROM saved_items s WHERE s.project_id = p.id)::bigint AS saved
         FROM projects p JOIN users u ON u.id = p.owner_id LEFT JOIN user_groups g ON g.id = p.group_id
         WHERE {VISIBLE} AND ($2::uuid IS NULL OR p.id = $2)"
    )
}

async fn list(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let projects: Vec<Project> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{} ORDER BY p.owner_id = $1 DESC, p.updated_at DESC",
        select()
    )))
    .bind(user.id)
    .bind(None::<Uuid>)
    .fetch_all(&s.store.pool)
    .await?;
    Ok(Json(
        json!({"projects":projects,"groups":crate::groups::shareable(&s.store.pool, &user).await?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct Input {
    name: Option<String>,
    description: Option<String>,
    instructions: Option<String>,
    color: Option<String>,
    scope: Option<String>,
    group_id: Option<Uuid>,
}

/// Checks a sharing choice (see `groups::may_share`); `current` is the group the
/// project is shared with now.
async fn check_scope(
    pool: &PgPool,
    user: &Identity,
    scope: &str,
    group: Option<Uuid>,
    current: Option<Uuid>,
) -> Result<Option<Uuid>, ApiError> {
    match scope {
        "personal" => Ok(None),
        "group" => {
            let group = group.ok_or_else(|| ApiError::bad("Choose a group to share it with"))?;
            crate::groups::may_share(pool, user, group, current).await?;
            Ok(Some(group))
        }
        _ => Err(ApiError::bad("Sharing must be personal or group")),
    }
}

fn clean(input: &Input) -> Result<(), ApiError> {
    if input
        .name
        .as_ref()
        .is_some_and(|n| n.trim().is_empty() || n.trim().chars().count() > 120)
    {
        return Err(ApiError::bad("Names are 1 to 120 characters"));
    }
    if input
        .description
        .as_ref()
        .is_some_and(|d| d.chars().count() > 1000)
    {
        return Err(ApiError::bad("Descriptions are up to 1,000 characters"));
    }
    if input
        .instructions
        .as_ref()
        .is_some_and(|d| d.chars().count() > 20000)
    {
        return Err(ApiError::bad("Instructions are up to 20,000 characters"));
    }
    if input
        .color
        .as_ref()
        .is_some_and(|c| !COLORS.contains(&c.as_str()))
    {
        return Err(ApiError::bad("Unknown color"));
    }
    Ok(())
}

/// Whether the person may have one more project.
async fn room(pool: &PgPool, user: Uuid) -> Result<(), ApiError> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE owner_id=$1")
        .bind(user)
        .fetch_one(pool)
        .await?;
    if count >= MAX_PROJECTS {
        return Err(ApiError::bad(
            "You have 200 projects, the most there can be",
        ));
    }
    Ok(())
}

/// A new personal project of the person's, for code that starts elsewhere (a
/// repository picked from a chat).
pub(crate) async fn start(
    pool: &PgPool,
    user: Uuid,
    name: &str,
    description: &str,
) -> Result<Uuid, ApiError> {
    room(pool, user).await?;
    let name: String = name.trim().chars().take(120).collect();
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name, description) VALUES ($1,$2,$3,$4)")
        .bind(id)
        .bind(user)
        .bind(if name.is_empty() { "Repository" } else { &name })
        .bind(description)
        .execute(pool)
        .await?;
    Ok(id)
}

async fn create(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Input>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    clean(&body)?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::bad("Give the project a name"))?;
    let scope = body.scope.clone().unwrap_or_else(|| "personal".into());
    let group = check_scope(&s.store.pool, &user, &scope, body.group_id, None).await?;
    room(&s.store.pool, user.id).await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name, description, instructions, color, scope, group_id) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(id)
        .bind(user.id)
        .bind(name)
        .bind(body.description.as_deref().unwrap_or("").trim())
        .bind(body.instructions.as_deref().unwrap_or("").trim())
        .bind(body.color.as_deref().unwrap_or("blue"))
        .bind(&scope)
        .bind(group)
        .execute(&s.store.pool)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"project":one(&s.store.pool, user.id, id).await?})),
    ))
}

async fn one(pool: &PgPool, user: Uuid, id: Uuid) -> Result<Project, ApiError> {
    sqlx::query_as(sqlx::AssertSqlSafe(select()))
        .bind(user)
        .bind(Some(id))
        .fetch_optional(pool)
        .await?
        .ok_or_else(ApiError::not_found)
}

async fn detail(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let project = one(pool, user.id, id).await?;
    // Only collections this person can open: a member never learns the names of ones
    // the owner was given by someone else.
    let collections: Vec<ProjectCollection> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT c.id, c.name, (SELECT COUNT(*) FROM knowledge_documents d WHERE d.collection_id = c.id)::bigint AS documents
         FROM project_collections pc JOIN knowledge_collections c ON c.id = pc.collection_id WHERE pc.project_id = $2 AND {} ORDER BY c.name",
        crate::knowledge::VISIBLE
    )))
    .bind(user.id)
    .bind(id)
    .fetch_all(pool)
    .await?;
    let (chats, more_chats) = chats_in(pool, id, user.id, CHATS_SHOWN).await?;
    let saved = crate::knowledge::saved::in_project(pool, user.id, id, 30).await?;
    // The app's code, for the owner, whose page offers to make one when there is none.
    let app: Option<String> = if project.mine {
        sqlx::query_scalar("SELECT id FROM apps WHERE project_id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
    } else {
        None
    };
    Ok(Json(
        json!({"project":project,"collections":collections,"chats":chats,"moreChats":more_chats,"saved":saved,"app":app}),
    ))
}

/// A person's chats a project page shows, newest first; `moreChats` says when there
/// are older ones (`project.chats` counts them all).
const CHATS_SHOWN: i64 = 50;

async fn chats_in(
    pool: &PgPool,
    project: Uuid,
    owner: Uuid,
    shown: i64,
) -> Result<(Vec<ProjectChat>, bool), sqlx::Error> {
    let page = Page {
        offset: 0,
        limit: shown,
    };
    let rows = sqlx::query_as(
        "SELECT id, title, updated_at FROM conversations WHERE project_id = $1 AND owner_id = $2 AND NOT archived ORDER BY updated_at DESC, id LIMIT $3",
    )
    .bind(project)
    .bind(owner)
    .bind(page.fetch())
    .fetch_all(pool)
    .await?;
    Ok(page.cut(rows))
}

pub(crate) async fn owned(pool: &PgPool, user: Uuid, id: Uuid) -> Result<(), ApiError> {
    let owner: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT p.owner_id FROM projects p WHERE p.id = $2 AND {VISIBLE}"
    )))
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    match owner {
        Some(owner) if owner == user => Ok(()),
        Some(_) => Err(ApiError::denied("Only the project's owner can change it")),
        None => Err(ApiError::not_found()),
    }
}

async fn update(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Input>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    owned(pool, user.id, id).await?;
    clean(&body)?;
    let group = match &body.scope {
        Some(scope) => {
            let current: Option<Uuid> =
                sqlx::query_scalar("SELECT group_id FROM projects WHERE id = $1")
                    .bind(id)
                    .fetch_one(pool)
                    .await?;
            Some(check_scope(pool, &user, scope, body.group_id, current).await?)
        }
        None => None,
    };
    sqlx::query(
        "UPDATE projects SET name = COALESCE($3, name), description = COALESCE($4, description), instructions = COALESCE($5, instructions),
             color = COALESCE($6, color), scope = COALESCE($7, scope), group_id = CASE WHEN $7 IS NULL THEN group_id ELSE $8 END, updated_at = NOW()
         WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .bind(body.name.as_deref().map(str::trim))
    .bind(body.description.as_deref().map(str::trim))
    .bind(body.instructions.as_deref().map(str::trim))
    .bind(&body.color)
    .bind(&body.scope)
    .bind(group.flatten())
    .execute(pool)
    .await?;
    Ok(Json(json!({"project":one(pool, user.id, id).await?})))
}

async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    owned(&s.store.pool, user.id, id).await?;
    crate::apps::lasting::stop_all(&s, id).await?;
    sqlx::query("DELETE FROM projects WHERE id = $1 AND owner_id = $2")
        .bind(id)
        .bind(user.id)
        .execute(&s.store.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Takes someone's saved item out of the owner's project. The item stays in its
/// author's Library; only the project loses it.
async fn remove_saved(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, item)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    owned(&s.store.pool, user.id, id).await?;
    let done = sqlx::query("UPDATE saved_items SET project_id = NULL, updated_at = NOW() WHERE id = $2 AND project_id = $1")
        .bind(id)
        .bind(item)
        .execute(&s.store.pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct Collections {
    collection_ids: Vec<Uuid>,
}

async fn set_collections(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Collections>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    owned(pool, user.id, id).await?;
    if body.collection_ids.len() > MAX_COLLECTIONS {
        return Err(ApiError::bad("A project can search up to 8 collections"));
    }
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM project_collections WHERE project_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    // Only collections the owner may open; members search them through the project.
    sqlx::query(
        "INSERT INTO project_collections (project_id, collection_id)
         SELECT $1, c.id FROM knowledge_collections c WHERE c.id = ANY($3)
           AND (c.owner_id = $2 OR c.scope = 'everyone' OR (c.scope = 'group' AND c.group_id IN (SELECT group_id FROM user_group_members WHERE user_id = $2)))",
    )
    .bind(id)
    .bind(user.id)
    .bind(&body.collection_ids)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE projects SET updated_at = NOW() WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT collection_id FROM project_collections WHERE project_id = $1")
            .bind(id)
            .fetch_all(pool)
            .await?;
    Ok(Json(json!({"collectionIds":ids})))
}

async fn conversation_project(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let project: Option<Option<Uuid>> =
        sqlx::query_scalar("SELECT project_id FROM conversations WHERE id = $1 AND owner_id = $2")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&s.store.pool)
            .await?;
    let project = project.ok_or_else(ApiError::not_found)?;
    let project = match project {
        Some(p) => one(&s.store.pool, user.id, p).await.ok(),
        None => None,
    };
    Ok(Json(json!({"project":project})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct SetProject {
    project_id: Option<Uuid>,
}

async fn set_conversation_project(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<SetProject>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    if let Some(project) = body.project_id {
        one(pool, user.id, project).await?;
        if crate::store::is_temporary(pool, user.id, id).await? {
            return Err(ApiError::bad(
                "A temporary chat can't be moved into a project",
            ));
        }
    }
    let done =
        sqlx::query("UPDATE conversations SET project_id = $3 WHERE id = $1 AND owner_id = $2")
            .bind(id)
            .bind(user.id)
            .bind(body.project_id)
            .execute(pool)
            .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    if let Some(project) = body.project_id {
        sqlx::query("UPDATE projects SET updated_at = NOW() WHERE id = $1")
            .bind(project)
            .execute(pool)
            .await?;
    }
    let project = match body.project_id {
        Some(p) => Some(one(pool, user.id, p).await?),
        None => None,
    };
    Ok(Json(json!({"project":project})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Database;

    #[tokio::test]
    async fn a_project_page_says_when_chats_go_on() {
        let Some(db) = Database::new().await else {
            return;
        };
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, username, display_name, role, password_hash) VALUES ($1, 'ana', 'Ana', 'user', 'x')")
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects (id, owner_id, name) VALUES ($1, $2, 'Thesis')")
            .bind(project)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        for n in 0..3 {
            sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1, $2, $3, 'm', $4)")
                .bind(Uuid::new_v4())
                .bind(owner)
                .bind(format!("chat {n}"))
                .bind(project)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let (chats, more) = chats_in(&db.pool, project, owner, 2).await.unwrap();
        assert_eq!((chats.len(), more), (2, true));
        let (chats, more) = chats_in(&db.pool, project, owner, 50).await.unwrap();
        assert_eq!((chats.len(), more), (3, false));
        db.close().await;
    }
}
