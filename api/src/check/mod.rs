//! Source check: a person selects a statement in a reply, presses Check this, and Chat
//! checks it against the sources the chat already has (sources.rs), keeping the result
//! with the selected words. A statement is shown as verified only when code verified it:
//! a quotation found word for word in a source, or a number that matches its run
//! (statement.rs). A model's reading of the passages found counts only when the words it
//! quotes are in the passage it names, and is shown as a reading, beside the passage.
//!
//! A check runs in the background, one at a time in a chat and up to the day's number
//! for a person; its request to the model is charged to them on a `check` usage row.
//! Anyone who can read the chat sees its checks; only its owner starts, repeats or
//! removes one. An administrator can turn checking off (kept results still show) and
//! name the model that reads passages; without one, the chat's own model reads them.

pub mod sources;
pub mod statement;
#[cfg(test)]
mod tests;

use crate::audit::{self, Action, Target};
use crate::background::{cut_while_thinking, think_little};
use crate::models::{self, ParameterOverrides};
use crate::store::{self, Require};
use crate::{
    auth::Identity, error::ApiError, files::Files, gateway::Gateway, knowledge::Knowledge,
    operations, AppState,
};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Row, Transaction};
use statement::Outcome;
use std::time::Duration;
use uuid::Uuid;

/// The words one check takes.
const MIN_STATEMENT: usize = 3;
const MAX_STATEMENT: usize = 2000;
/// Characters of the reply before and after the words that are kept to place them.
const ANCHOR: usize = 64;
/// Characters of the reply around the words the model reads, each side.
const AROUND: usize = 400;
/// How long a whole check may take, the model's answer within it, and how long a
/// replica holds a check it runs.
const TIMEOUT: Duration = Duration::from_secs(3 * 60);
const ASK_TIMEOUT: Duration = Duration::from_secs(90);
const CLAIM_SECS: i64 = 4 * 60;
/// Checks a chat lists.
const LISTED: i64 = 200;

/// Whether checking is on, the model that reads passages (None: the chat's own), and
/// how many checks one person may start in a day.
#[derive(Clone, Debug, PartialEq, sqlx::FromRow)]
pub struct Settings {
    pub enabled: bool,
    pub model: Option<String>,
    pub daily_limit: i32,
}

pub async fn settings(pool: &PgPool) -> Result<Settings, sqlx::Error> {
    sqlx::query_as("SELECT enabled, model, daily_limit FROM source_check_settings WHERE id")
        .fetch_one(pool)
        .await
}

/// Whether Check this is offered on this server.
pub async fn available(s: &AppState) -> bool {
    s.gateway.is_some() && settings(&s.store.pool).await.is_ok_and(|x| x.enabled)
}

/// Saves the settings and records who changed them.
pub async fn save_settings(
    pool: &PgPool,
    admin: Uuid,
    change: Settings,
) -> Result<Settings, ApiError> {
    if !(1..=10_000).contains(&change.daily_limit) {
        return Err(ApiError::bad(
            "Checks started a day for one person must be between 1 and 10,000",
        ));
    }
    let model = crate::gateway::model_name(change.model)?;
    let mut tx = operations::admin_transaction(pool, admin).await?;
    let saved: Settings = sqlx::query_as(
        "UPDATE source_check_settings SET enabled = $1, model = $2, daily_limit = $3, updated_at = NOW()
         WHERE id RETURNING enabled, model, daily_limit",
    )
    .bind(change.enabled)
    .bind(&model)
    .bind(change.daily_limit)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        Some(admin),
        Action::SOURCE_CHECK_UPDATE,
        Target::site(),
        json!({"enabled": saved.enabled, "model": saved.model, "dailyLimit": saved.daily_limit}),
    )
    .await?;
    tx.commit().await?;
    Ok(saved)
}

/// What a person asks to check: words of a reply in their chat, and where they are in
/// the reply as drawn (the text just before and after them, and how far in they start).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewCheck {
    pub message_id: Uuid,
    pub statement: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub position: i64,
}

const COLUMNS: &str = "id, message_id, statement, prefix, suffix, position,
    CASE WHEN status = 'running' AND claimed_until < NOW() THEN 'failed' ELSE status END AS status,
    outcome, result,
    CASE WHEN status = 'running' AND claimed_until < NOW() THEN 'It stopped before it finished. Check it again.' ELSE error END AS error,
    model, created_at, finished_at";

fn check_json(r: &sqlx::postgres::PgRow) -> Value {
    json!({"id": r.get::<Uuid, _>("id"), "messageId": r.get::<Uuid, _>("message_id"),
        "statement": r.get::<String, _>("statement"), "prefix": r.get::<String, _>("prefix"),
        "suffix": r.get::<String, _>("suffix"), "position": r.get::<i32, _>("position"),
        "status": r.get::<String, _>("status"), "outcome": r.get::<Option<String>, _>("outcome"),
        "result": r.get::<Value, _>("result"), "error": r.get::<Option<String>, _>("error"),
        "model": r.get::<Option<String>, _>("model"),
        "createdAt": r.get::<DateTime<Utc>, _>("created_at"),
        "finishedAt": r.get::<Option<DateTime<Utc>>, _>("finished_at")})
}

async fn one(pool: &PgPool, id: Uuid) -> Result<Value, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM source_checks WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)?;
    Ok(check_json(&row))
}

/// A chat's newest `LISTED` checks, oldest first, for anyone who may read the chat;
/// `mine` says whether the viewer is its owner, who alone may change them.
pub async fn list(pool: &PgPool, viewer: Uuid, conversation: Uuid) -> Result<Value, ApiError> {
    let owner: Uuid = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT c.owner_id FROM conversations c WHERE c.id = $2 AND (c.owner_id = $1 OR {})",
        crate::shares::SEES
    )))
    .bind(viewer)
    .bind(conversation)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)?;
    // A viewer who is not the owner sees checks only of the replies they are shown.
    let shown = if owner == viewer {
        String::new()
    } else {
        format!(" AND message_id IN {}", crate::shares::path_ids("$1"))
    };
    let checks: Vec<Value> = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM (SELECT {COLUMNS} FROM source_checks WHERE conversation_id = $1{shown}
                        ORDER BY created_at DESC, id DESC LIMIT $2) newest
         ORDER BY created_at, id"
    )))
    .bind(conversation)
    .bind(LISTED)
    .fetch_all(pool)
    .await?
    .iter()
    .map(check_json)
    .collect();
    Ok(json!({"checks": checks, "mine": owner == viewer}))
}

fn off() -> ApiError {
    ApiError::denied("Source check is off on this server")
}

/// The person's own chat, locked for the rest of `tx`, or not found.
async fn own_chat(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    conversation: Uuid,
) -> Result<(), ApiError> {
    store::require_owner(tx, owner, Require::EnabledNoPasswordChange).await?;
    let mine: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = $1 AND owner_id = $2)",
    )
    .bind(conversation)
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?;
    if mine {
        Ok(())
    } else {
        Err(ApiError::not_found())
    }
}

/// Whether one more check may start in the chat now: none running in it, and the
/// person under the day's number, which this one is then counted toward. The caller
/// holds the person's row lock.
async fn admit(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    conversation: Uuid,
    daily_limit: i32,
) -> Result<(), ApiError> {
    // A check its replica left running has stopped.
    sqlx::query(
        "UPDATE source_checks SET status = 'failed', error = 'It stopped before it finished. Check it again.',
             claimed_until = NULL, finished_at = NOW()
         WHERE conversation_id = $1 AND status = 'running' AND claimed_until < NOW()",
    )
    .bind(conversation)
    .execute(&mut **tx)
    .await?;
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_checks WHERE conversation_id = $1 AND status = 'running')",
    )
    .bind(conversation)
    .fetch_one(&mut **tx)
    .await?;
    if running {
        return Err(ApiError::too_many(
            "A check is already running in this chat. Wait for it to finish.",
        ));
    }
    let today = "(NOW() AT TIME ZONE 'UTC')::date";
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM source_check_days WHERE owner_id = $1 AND day < {today}"
    )))
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    let done: i32 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COALESCE((SELECT checks FROM source_check_days WHERE owner_id = $1 AND day = {today}), 0)"
    )))
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?;
    if done >= daily_limit {
        return Err(ApiError::too_many(format!(
            "You have started {daily_limit} checks today, the most for one day. More can start after 00:00 UTC."
        )));
    }
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO source_check_days (owner_id, day, checks) VALUES ($1, {today}, 1)
         ON CONFLICT (owner_id, day) DO UPDATE SET checks = source_check_days.checks + 1"
    )))
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The first `n` characters of `text`, or the last ones.
fn first_chars(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}
fn last_chars(text: &str, n: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(n)).collect()
}

/// Records a new check of words in a finished reply of the person's own chat, as
/// running. Returns it and the id of its run, which the caller starts.
pub async fn start(
    pool: &PgPool,
    user: &Identity,
    conversation: Uuid,
    new: NewCheck,
) -> Result<(Value, Uuid), ApiError> {
    let settings = settings(pool).await?;
    if !settings.enabled {
        return Err(off());
    }
    let statement = new.statement.trim();
    if !(MIN_STATEMENT..=MAX_STATEMENT).contains(&statement.chars().count()) {
        return Err(ApiError::bad(
            "Select between 3 and 2,000 characters of a reply to check",
        ));
    }
    let mut tx = pool.begin().await?;
    own_chat(&mut tx, user.id, conversation).await?;
    let reply: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE id = $1 AND conversation_id = $2 AND role = 'assistant'
                       AND status IN ('completed', 'interrupted') AND content <> '')",
    )
    .bind(new.message_id)
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await?;
    if !reply {
        return Err(ApiError::bad(
            "Select words in a finished reply of this chat",
        ));
    }
    admit(&mut tx, user.id, conversation, settings.daily_limit).await?;
    let (id, run) = (Uuid::new_v4(), Uuid::new_v4());
    let inserted = sqlx::query(
        "INSERT INTO source_checks (id, owner_id, conversation_id, message_id, statement, prefix, suffix, position,
                                    status, run_id, claimed_until)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'running', $9, NOW() + make_interval(secs => $10))",
    )
    .bind(id)
    .bind(user.id)
    .bind(conversation)
    .bind(new.message_id)
    .bind(statement)
    .bind(last_chars(&new.prefix, ANCHOR))
    .bind(first_chars(&new.suffix, ANCHOR))
    .bind(new.position.clamp(0, 10_000_000) as i32)
    .bind(run)
    .bind(CLAIM_SECS as f64)
    .execute(&mut *tx)
    .await;
    running_once(inserted)?;
    tx.commit().await?;
    Ok((one(pool, id).await?, run))
}

/// A second check running in the chat at the same moment meets the unique index.
fn running_once(
    done: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> Result<sqlx::postgres::PgQueryResult, ApiError> {
    done.map_err(
        |e| match e.as_database_error().and_then(|d| d.constraint()) {
            Some("source_checks_conversation_id_running_idx") => ApiError::too_many(
                "A check is already running in this chat. Wait for it to finish.",
            ),
            _ => e.into(),
        },
    )
}

/// Runs one of the person's checks again, with the sources the chat has now.
pub async fn again(
    pool: &PgPool,
    user: &Identity,
    conversation: Uuid,
    id: Uuid,
) -> Result<(Value, Uuid), ApiError> {
    let settings = settings(pool).await?;
    if !settings.enabled {
        return Err(off());
    }
    let mut tx = pool.begin().await?;
    own_chat(&mut tx, user.id, conversation).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_checks WHERE id = $1 AND conversation_id = $2 AND owner_id = $3)",
    )
    .bind(id)
    .bind(conversation)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }
    admit(&mut tx, user.id, conversation, settings.daily_limit).await?;
    let run = Uuid::new_v4();
    let updated = sqlx::query(
        "UPDATE source_checks SET status = 'running', outcome = NULL, result = '{}'::jsonb, error = NULL, model = NULL,
             run_id = $2, claimed_until = NOW() + make_interval(secs => $3), finished_at = NULL
         WHERE id = $1",
    )
    .bind(id)
    .bind(run)
    .bind(CLAIM_SECS as f64)
    .execute(&mut *tx)
    .await;
    running_once(updated)?;
    tx.commit().await?;
    Ok((one(pool, id).await?, run))
}

/// Removes one of the person's checks; one still running stops counting.
pub async fn remove(
    pool: &PgPool,
    user: Uuid,
    conversation: Uuid,
    id: Uuid,
) -> Result<(), ApiError> {
    let done = sqlx::query(
        "DELETE FROM source_checks WHERE id = $1 AND conversation_id = $2 AND owner_id = $3",
    )
    .bind(id)
    .bind(conversation)
    .bind(user)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(())
}

/// What a check needs to run, apart from the request that started it.
#[derive(Clone)]
pub struct Context {
    pub pool: PgPool,
    pub files: Files,
    pub gateway: Option<Gateway>,
    pub knowledge: Option<Knowledge>,
}

impl Context {
    pub fn of(s: &AppState) -> Self {
        Self {
            pool: s.store.pool.clone(),
            files: s.store.files.clone(),
            gateway: s.gateway.clone(),
            knowledge: s.knowledge.clone(),
        }
    }
}

/// What a finished check came to.
#[derive(Debug)]
pub(crate) struct Done {
    pub outcome: Outcome,
    pub result: Value,
    pub model: Option<String>,
}

/// Runs a check and records how it went. A run that was removed or started again
/// meanwhile records nothing.
pub async fn run(ctx: Context, id: Uuid, run: Uuid) {
    let done = match tokio::time::timeout(TIMEOUT, check(&ctx, id, run)).await {
        Ok(done) => done,
        Err(_) => Err("The check took too long. Check it again.".to_owned()),
    };
    let saved = match done {
        Ok(done) => {
            sqlx::query(
                "UPDATE source_checks SET status = 'done', outcome = $3, result = $4, model = $5, error = NULL,
                     claimed_until = NULL, finished_at = NOW()
                 WHERE id = $1 AND run_id = $2 AND status = 'running'",
            )
            .bind(id)
            .bind(run)
            .bind(done.outcome.as_str())
            .bind(done.result)
            .bind(done.model)
            .execute(&ctx.pool)
            .await
        }
        Err(why) => {
            tracing::info!(check = %id, "a source check did not finish: {why}");
            sqlx::query(
                "UPDATE source_checks SET status = 'failed', error = $3, claimed_until = NULL, finished_at = NOW()
                 WHERE id = $1 AND run_id = $2 AND status = 'running'",
            )
            .bind(id)
            .bind(run)
            .bind(why.chars().take(500).collect::<String>())
            .execute(&ctx.pool)
            .await
        }
    };
    if let Err(error) = saved {
        tracing::warn!(check = %id, "could not record a source check: {error}");
    }
}

/// The check itself, as its owner: code first, then a model's reading of the passages
/// found. The error is a sentence for the person.
pub(crate) async fn check(ctx: &Context, id: Uuid, run: Uuid) -> Result<Done, String> {
    let pool = &ctx.pool;
    let failed = |e: ApiError| {
        tracing::warn!(check = %id, "source check: {}", e.1);
        "Chat could not read this chat's sources".to_owned()
    };
    let row: Option<(Uuid, Uuid, Uuid, String, String)> = sqlx::query_as(
        "SELECT s.owner_id, s.conversation_id, s.message_id, s.statement, m.content FROM source_checks s
         JOIN messages m ON m.id = s.message_id WHERE s.id = $1 AND s.run_id = $2 AND s.status = 'running'",
    )
    .bind(id)
    .bind(run)
    .fetch_optional(pool)
    .await
    .map_err(|e| failed(e.into()))?;
    let Some((owner, conversation, message, words, reply)) = row else {
        return Err("It was removed".into());
    };
    let owner = crate::background::identity_of(pool, owner)
        .await
        .map_err(|e| failed(e.into()))?
        .ok_or("Your account is off")?;
    let searchable = ctx.knowledge.is_some() && ctx.gateway.is_some();
    let sources = sources::gather(
        pool,
        &ctx.files,
        searchable,
        owner.id,
        conversation,
        message,
    )
    .await
    .map_err(failed)?;
    let done = |outcome: Outcome, mut result: Value, model: Option<String>| {
        // Files that could not be read were not checked; the result says so apart.
        if !sources.unread.is_empty() {
            result["unread"] = json!(sources.unread);
        }
        Done {
            outcome,
            result,
            model,
        }
    };
    if sources.is_empty() {
        return Ok(done(
            Outcome::NoSources,
            json!({"findings": [], "searched": []}),
            None,
        ));
    }
    let searched = sources.names(pool).await;
    // What code can establish, with no model.
    let mut quoted = vec![];
    for quotation in statement::quotations(&words) {
        let found = sources
            .look_up(pool, owner.id, &quotation)
            .await
            .map_err(failed)?;
        quoted.push((quotation, found));
    }
    if let Some((outcome, findings)) = statement::settled(&words, &quoted, sources.runs.as_ref()) {
        return Ok(done(
            outcome,
            json!({"findings": findings, "searched": searched}),
            None,
        ));
    }
    // The passages most like the statement, and a model's reading of them.
    let passages = sources
        .passages(ctx.knowledge.as_ref(), ctx.gateway.as_ref(), &owner, &words)
        .await?;
    if passages.is_empty() {
        return Ok(done(
            Outcome::NotFound,
            json!({"findings": [], "searched": searched, "passages": 0}),
            None,
        ));
    }
    let gateway = ctx
        .gateway
        .as_ref()
        .ok_or("Chat has no gateway to ask a model")?;
    let model = model_for(pool, conversation, message).await?;
    let resolved =
        models::resolve_request(pool, gateway, &owner, &model, ParameterOverrides::default())
            .await
            .map_err(|e| format!("The check model is not available: {}", e.1))?;
    if resolved.model == "auto" {
        return Err(
            "The check needs a model by name. Ask an administrator to name a check model.".into(),
        );
    }
    let context = sources::context(&reply, &words, AROUND);
    let mut body = statement::request(&resolved.model, &words, &context, &passages);
    let most = think_little(
        &mut body,
        Some(&resolved.capabilities),
        statement::ANSWER_TOKENS,
    );
    let response = charged(pool, gateway, &owner, &resolved.model, most, &body).await?;
    if cut_while_thinking(&response) {
        return Err("The model spent its whole allowance thinking and gave no reading. A check model that can answer without thinking suits checks better.".into());
    }
    let answer = response["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("");
    let (outcome, mut result) = statement::read(answer, &passages)?;
    result["searched"] = json!(searched);
    result["passages"] = json!(passages.len());
    Ok(done(outcome, result, Some(resolved.model)))
}

/// The model that reads passages: the one an administrator named, else the chat's own,
/// else, for a chat on Auto, the one that wrote the reply.
async fn model_for(pool: &PgPool, conversation: Uuid, message: Uuid) -> Result<String, String> {
    let named = settings(pool)
        .await
        .map_err(|_| "Chat could not read the check settings".to_owned())?
        .model;
    if let Some(model) = named {
        return Ok(model);
    }
    let (chat, served): (String, Option<String>) = sqlx::query_as(
        "SELECT c.model, m.settings->>'model' FROM conversations c JOIN messages m ON m.conversation_id = c.id
         WHERE c.id = $1 AND m.id = $2",
    )
    .bind(conversation)
    .bind(message)
    .fetch_one(pool)
    .await
    .map_err(|_| "Chat could not read this chat's model".to_owned())?;
    [Some(chat), served]
        .into_iter()
        .flatten()
        .find(|m| !m.is_empty() && m != "auto")
        .ok_or_else(|| {
            "The check needs a model by name. Ask an administrator to name a check model.".into()
        })
}

/// One completion as `user`, on a leased `check` usage row that is settled with what
/// the gateway reports. The error is a sentence for the person.
async fn charged(
    pool: &PgPool,
    gateway: &Gateway,
    user: &Identity,
    model: &str,
    max_tokens: i32,
    body: &Value,
) -> Result<Value, String> {
    let generation = Uuid::new_v4();
    let reserved: Result<(), ApiError> = async {
        let mut tx = pool.begin().await?;
        if !store::lock_owner(&mut tx, user.id, Require::Enabled).await? {
            return Err(ApiError::denied("The account is off"));
        }
        operations::reserve_check_in(
            &mut tx,
            user.id,
            generation,
            model,
            max_tokens,
            body.to_string().len(),
            ASK_TIMEOUT.as_secs() as i64 + 60,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    reserved.map_err(|e| e.1)?;
    let answer = gateway.complete(user, body, ASK_TIMEOUT).await;
    let (usage, status) = match &answer {
        Ok(response) => (response.get("usage").cloned(), "completed"),
        Err(_) => (None, "error"),
    };
    let settled: Result<(), ApiError> = async {
        let mut tx = pool.begin().await?;
        operations::finish_in(&mut tx, generation, usage.as_ref(), status).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    if settled.is_err() {
        tracing::warn!("could not settle a source check's usage");
    }
    answer.map_err(|e| format!("The model did not answer: {}", e.1))
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/conversations/{id}/checks",
            get(list_route).post(start_route),
        )
        .route(
            "/api/conversations/{id}/checks/{check}",
            delete(remove_route),
        )
        .route(
            "/api/conversations/{id}/checks/{check}/again",
            post(again_route),
        )
        .route("/api/admin/source-check", get(admin_read).put(admin_save))
        .with_state(state)
}

async fn list_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    Ok(Json(list(&s.store.pool, user.id, id).await?))
}

async fn start_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<NewCheck>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    if s.gateway.is_none() {
        return Err(crate::gateway::not_configured());
    }
    let (check, run_id) = start(&s.store.pool, &user, id, body).await?;
    let check_id: Uuid =
        serde_json::from_value(check["id"].clone()).map_err(|_| ApiError::internal())?;
    tokio::spawn(run(Context::of(&s), check_id, run_id));
    Ok((StatusCode::ACCEPTED, Json(json!({"check": check}))))
}

async fn again_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, check)): Path<(Uuid, Uuid)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let user = s.auth.require(&headers, true).await?;
    if s.gateway.is_none() {
        return Err(crate::gateway::not_configured());
    }
    let (value, run_id) = again(&s.store.pool, &user, id, check).await?;
    tokio::spawn(run(Context::of(&s), check, run_id));
    Ok((StatusCode::ACCEPTED, Json(json!({"check": value}))))
}

async fn remove_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, check)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    remove(&s.store.pool, user.id, id, check).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn admin_json(pool: &PgPool, s: &AppState) -> Result<Value, ApiError> {
    let settings = settings(pool).await?;
    let updated_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT updated_at FROM source_check_settings WHERE id")
            .fetch_one(pool)
            .await?;
    Ok(
        json!({"enabled": settings.enabled, "model": settings.model, "dailyLimit": settings.daily_limit,
        "gateway": s.gateway.is_some(), "updatedAt": updated_at}),
    )
}

async fn admin_read(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    s.auth.require_admin(&headers, false).await?;
    Ok(Json(admin_json(&s.store.pool, &s).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdminChange {
    enabled: bool,
    model: Option<String>,
    daily_limit: i32,
}

async fn admin_save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AdminChange>,
) -> Result<Json<Value>, ApiError> {
    let admin = s.auth.require_admin(&headers, true).await?;
    save_settings(
        &s.store.pool,
        admin.id,
        Settings {
            enabled: body.enabled,
            model: body.model,
            daily_limit: body.daily_limit,
        },
    )
    .await?;
    Ok(Json(admin_json(&s.store.pool, &s).await?))
}
