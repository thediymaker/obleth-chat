//! Shared chats: an owner shares a chat, read-only and live, with one group or with
//! every signed-in account that has its link. Viewers read it as it grows, open its
//! attachments and images, and can fork it into a chat of their own. They can open the
//! app its workspace runs only when the owner shares that too. Everything that changes
//! the chat stays the owner's.

use crate::{
    auth::Identity,
    error::ApiError,
    groups::{may_share, shareable},
    AppState,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/conversations/{id}/share",
            get(sharing).put(set_sharing),
        )
        .route("/api/shared/{id}", get(read))
        .route("/api/shared/{id}/fork", post(fork))
        .route("/api/shared/{id}/attachments/{file}", get(attachment))
        .route("/api/shared/{id}/images/{image}", get(image))
        .with_state(state)
}

/// Chats person $1 may read besides their own, as SQL over `c`. A disabled owner's
/// chats are hidden with the rest of their account.
pub const SEES: &str = "(c.share_scope = 'signed_in' OR (c.share_scope = 'group' AND c.share_group_id IN (SELECT group_id FROM user_group_members WHERE user_id = $1)))
    AND EXISTS (SELECT 1 FROM users u WHERE u.id = c.owner_id AND u.enabled)";

/// The messages on the selected path of chat `chat` (an SQL parameter such as "$3"), as
/// an SQL subquery of their ids: all a viewer who is not the owner sees of the chat.
/// Replaced versions, and whatever hangs off them, stay the owner's.
pub fn path_ids(chat: &str) -> String {
    format!(
        "(WITH RECURSIVE path AS (
           SELECT pm.id, pm.parent_message_id, 0 AS depth FROM messages pm
             JOIN conversations pc ON pc.selected_leaf_id = pm.id
             WHERE pc.id = {chat} AND pm.conversation_id = pc.id
           UNION ALL SELECT pm.id, pm.parent_message_id, p.depth + 1 FROM messages pm
             JOIN path p ON pm.id = p.parent_message_id
             WHERE pm.conversation_id = {chat} AND p.depth < 200
         ) SELECT id FROM path)"
    )
}

/// The owner of a chat `viewer` may read, or not found.
async fn readable(pool: &PgPool, viewer: Uuid, id: Uuid) -> Result<Uuid, ApiError> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT c.owner_id FROM conversations c WHERE c.id = $2 AND (c.owner_id = $1 OR {SEES})"
    )))
    .bind(viewer)
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// Who a chat is shared with, and whose it is.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Share {
    scope: String,
    group_id: Option<Uuid>,
    group_name: Option<String>,
    owner_name: String,
    /// Whether the people it is shared with may open its workspace's app.
    preview_shared: bool,
}

async fn share(pool: &PgPool, id: Uuid) -> Result<Share, ApiError> {
    Ok(sqlx::query_as(
        "SELECT c.share_scope AS scope, c.share_group_id AS group_id, g.name AS group_name, u.display_name AS owner_name, c.share_preview AS preview_shared
         FROM conversations c JOIN users u ON u.id = c.owner_id LEFT JOIN user_groups g ON g.id = c.share_group_id WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

async fn owned(pool: &PgPool, user: &Identity, id: Uuid) -> Result<Option<Uuid>, ApiError> {
    let row: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT share_group_id FROM conversations WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(user.id)
    .fetch_optional(pool)
    .await?;
    row.ok_or_else(ApiError::not_found)
}

async fn sharing(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    owned(pool, &user, id).await?;
    // Whether there is an app to share, and whether what runs now stays the owner's.
    let app = match app(&s, user.id, id).await? {
        Some(sandbox) => json!({"ownerOnly": sandbox.owner_only}),
        None => Value::Null,
    };
    Ok(Json(
        json!({"share":share(pool, id).await?,"groups":shareable(pool, &user).await?,"app":app}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct ShareInput {
    scope: String,
    group_id: Option<Uuid>,
    /// Whether they may also open the app the chat's workspace runs. Left out, it stays
    /// as it was for the same people and is off for others.
    preview: Option<bool>,
}

async fn set_sharing(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<ShareInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    let current = owned(pool, &user, id).await?;
    if body.scope != "none" && crate::store::is_temporary(pool, user.id, id).await? {
        return Err(ApiError::bad("A temporary chat can't be shared"));
    }
    let group = match body.scope.as_str() {
        "none" | "signed_in" => None,
        "group" => {
            let group = body
                .group_id
                .ok_or_else(|| ApiError::bad("Choose a group to share it with"))?;
            may_share(pool, &user, group, current).await?;
            Some(group)
        }
        _ => {
            return Err(ApiError::bad(
                "Share with no one, a group, or anyone signed in",
            ))
        }
    };
    sqlx::query(
        "UPDATE conversations SET share_scope = $3, share_group_id = $4,
             share_preview = $3 <> 'none' AND COALESCE($5, share_preview AND share_scope = $3 AND share_group_id IS NOT DISTINCT FROM $4)
         WHERE id = $1 AND owner_id = $2",
    )
        .bind(id)
        .bind(user.id)
        .bind(&body.scope)
        .bind(group)
        .bind(body.preview)
        .execute(pool)
        .await?;
    Ok(Json(json!({"share":share(pool, id).await?})))
}

/// The chat as a viewer reads it. Its own settings stay out, each reply shows only
/// its shareable settings (never the owner's instructions), and images and
/// attachments point at the shared routes. Tool activity stays: it is part of
/// the conversation. What Chat recalled or learned about the owner does not.
async fn read(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let pool = &s.store.pool;
    let owner = readable(pool, user.id, id).await?;
    // A viewer that already has this version is told so without the transcript.
    let tag = version(pool, id).await?;
    let response = if unchanged(&headers, &tag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(shared(&s, &user, owner, id).await?).into_response()
    };
    let mut response = tagged(response, &tag)?;
    // Revalidated on every read; never served from a cache unasked, and kept only by
    // the reader's own browser: who may read it depends on their sign-in.
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok(response)
}

/// Whether the request already has the version `tag` names (If-None-Match).
pub(crate) fn unchanged(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|sent| sent.split(',').any(|t| t.trim() == tag))
}

/// The response with its version's ETag.
pub(crate) fn tagged(mut response: Response, tag: &str) -> Result<Response, ApiError> {
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(tag).map_err(|_| ApiError::internal())?,
    );
    Ok(response)
}

/// A validator for everything the shared view shows: the chat's row, its sharing, its
/// owner's and group's names, and each message's state and sizes. Reads no message text.
async fn version(pool: &PgPool, id: Uuid) -> Result<String, ApiError> {
    let digest: String = sqlx::query_scalar(
        "SELECT md5(concat_ws('|', c.updated_at, c.title, c.active_generation, c.generation_cancel_requested,
                c.share_scope, c.share_group_id, c.share_preview, c.selected_leaf_id, g.name, u.display_name,
                (SELECT concat_ws(':', s.slug, s.owner_only) FROM sandboxes s WHERE s.conversation_id = c.id),
                (SELECT string_agg(concat_ws(':', m.id, m.status, octet_length(m.content),
                        octet_length(m.reasoning_content), pg_column_size(m.activity)), ',' ORDER BY m.ordinal)
                 FROM messages m WHERE m.conversation_id = c.id)))
         FROM conversations c JOIN users u ON u.id = c.owner_id
         LEFT JOIN user_groups g ON g.id = c.share_group_id WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    Ok(format!("\"{digest}\""))
}

async fn shared(s: &AppState, user: &Identity, owner: Uuid, id: Uuid) -> Result<Value, ApiError> {
    let pool = &s.store.pool;
    let conversation = s.store.read_shared(owner, id).await?;
    let mut value = serde_json::to_value(conversation).map_err(|_| ApiError::internal())?;
    if let Some(c) = value.as_object_mut() {
        c.remove("settings");
    }
    let images = format!("/api/shared/{id}/images/");
    for m in value["messages"].as_array_mut().into_iter().flatten() {
        // How the owner rated a reply is theirs alone.
        if let Some(m) = m.as_object_mut() {
            m.remove("feedback");
        }
        if let Some(text) = m["content"].as_str() {
            m["content"] = json!(text.replace("/api/images/", &images));
        }
        if let Some(settings) = m.get_mut("settings").filter(|s| !s.is_null()) {
            *settings = crate::store::shareable_settings(settings);
        }
        if let Some(activity) = m.get_mut("activity").filter(|a| a.is_array()) {
            *activity = crate::store::shareable_activity(activity);
        }
        for a in m["attachments"].as_array_mut().into_iter().flatten() {
            if let Some(file) = a["id"].as_str().map(str::to_owned) {
                a["url"] = json!(format!("/api/shared/{id}/attachments/{file}"));
            }
        }
    }
    let mut share =
        serde_json::to_value(share(pool, id).await?).map_err(|_| ApiError::internal())?;
    share["preview"] = json!(preview(s, user.id, id).await?);
    Ok(json!({"conversation":value,"share":share,"mine":owner == user.id}))
}

/// Where a viewer opens the chat's preview, when the chat has a workspace and they may
/// see its preview: Chat's page for it, which wakes the workspace if it sleeps.
async fn preview(s: &AppState, viewer: Uuid, id: Uuid) -> Result<Option<String>, ApiError> {
    Ok(app(s, viewer, id)
        .await?
        .map(|sandbox| format!("/preview/{}", sandbox.slug)))
}

/// The chat's workspace, when previews are set up here and `viewer` may open its own.
async fn app(
    s: &AppState,
    viewer: Uuid,
    id: Uuid,
) -> Result<Option<crate::sandbox::Sandbox>, ApiError> {
    let Some(sandboxes) = s
        .sandboxes
        .as_ref()
        .filter(|sb| sb.config().preview_domain.is_some())
    else {
        return Ok(None);
    };
    let slug: Option<String> =
        sqlx::query_scalar("SELECT slug FROM sandboxes WHERE conversation_id = $1")
            .bind(id)
            .fetch_optional(&s.store.pool)
            .await?;
    match slug {
        Some(slug) => sandboxes.viewable(&slug, viewer).await,
        None => Ok(None),
    }
}

async fn fork(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let owner = readable(&s.store.pool, user.id, id).await?;
    // A fork copies the chat's files inside its transaction, each one whole in
    // memory and, with object storage, over a second database connection. A few at
    // a time keeps a burst of forks from taking every connection or the memory.
    static FORKING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _turn = FORKING.acquire().await.map_err(|_| ApiError::internal())?;
    // Room for its largest file in the memory uploads share, taken before the
    // transaction as an upload takes it: one file is in memory at a time.
    let largest: i64 = sqlx::query_scalar(
        "SELECT GREATEST( \
           (SELECT COALESCE(MAX(a.size), 0) FROM attachments a JOIN message_attachments ma ON ma.attachment_id = a.id \
            JOIN messages m ON m.id = ma.message_id WHERE m.conversation_id = $1), \
           (SELECT COALESCE(MAX(size), 0) FROM generated_images WHERE conversation_id = $1))::BIGINT",
    )
    .bind(id)
    .fetch_one(&s.store.pool)
    .await?;
    let _memory = crate::attachments::hold(largest.max(0) as usize).await?;
    let conversation = s.store.fork_shared(user.id, owner, id).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"conversation":conversation})),
    ))
}

async fn attachment(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, file)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let owner = readable(&s.store.pool, user.id, id).await?;
    // A viewer opens only files of the messages they are shown; the owner, any of theirs.
    let shown = if owner == user.id {
        String::new()
    } else {
        format!(" AND m.id IN {}", path_ids("$3"))
    };
    let row: Option<crate::attachments::DownloadRow> = sqlx::query_as(
        sqlx::AssertSqlSafe(format!("SELECT a.name, {}, a.data, a.object_key FROM attachments a
         WHERE a.id = $1 AND a.owner_id = $2
           AND EXISTS (SELECT 1 FROM message_attachments ma JOIN messages m ON m.id = ma.message_id WHERE ma.attachment_id = a.id AND m.conversation_id = $3{shown})", crate::attachments::SERVED_TYPE)),
    )
    .bind(file)
    .bind(owner)
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?;
    let (name, mime, data, key) = row.ok_or_else(ApiError::not_found)?;
    let body = s
        .store
        .files
        .body(data, key, crate::attachments::MAX_FILE_BYTES)
        .await?;
    crate::attachments::file_response(&name, &mime, true, body)
}

async fn image(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, image)): Path<(Uuid, Uuid)>,
) -> Result<Response, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    readable(&s.store.pool, user.id, id).await?;
    let row: Option<(String, Option<Vec<u8>>, Option<String>)> = sqlx::query_as(
        "SELECT mime_type, data, object_key FROM generated_images WHERE id = $1 AND conversation_id = $2",
    )
    .bind(image)
    .bind(id)
    .fetch_optional(&s.store.pool)
    .await?;
    let (mime, data, key) = row.ok_or_else(ApiError::not_found)?;
    let data = s
        .store
        .files
        .read(data, key, crate::images::MAX_IMAGE_BYTES)
        .await?;
    crate::images::image_response(&mime, data)
}
