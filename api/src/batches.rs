//! Batches: a spreadsheet of inputs turned into one request per row, run in the
//! background by the gateway's `/v1/batches` as the person, and handed back as the
//! same spreadsheet with the answers added.
//!
//! The gateway owns the batch: its queue, its progress and its results, private to
//! the person's gateway identity. Chat keeps only what it needs to put the answers
//! back next to the rows they came from (`batch_sources`), and the tags and names
//! people give their batches (`batch_labels`).

use std::collections::{HashMap, HashSet};
use std::io::Read;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use chrono::{DateTime, TimeZone, Utc};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

use crate::{
    auth::Identity,
    error::ApiError,
    gateway::{reason, upstream_error, valid_model, Gateway},
    AppState,
};

/// Most rows in one batch: the gateway takes up to 50,000 requests per file.
pub const MAX_ROWS: usize = 50_000;
const MAX_COLUMNS: usize = 200;
const MAX_COLUMN_NAME: usize = 200;
/// Most characters in one cell.
const MAX_CELL: usize = 100_000;
const MAX_PROMPT: usize = 50_000;
const MAX_NAME: usize = 200;
/// The JSON a browser may send to start a batch.
const MAX_BODY: usize = 96 * 1024 * 1024;
/// Spreadsheets being read at once: each is held whole while it is checked.
static READING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// The input file sent to the gateway (its own limit is 200 MB by default).
const MAX_FILE: usize = 190 * 1024 * 1024;
/// What a results download may read from the gateway, answers and errors together.
/// The answers are held while the spreadsheet is written out, so this and
/// DOWNLOADS bound what downloads take of the server's memory.
const MAX_RESULTS: usize = 192 * 1024 * 1024;
/// Results being put together at once.
static DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
/// How long a browser may leave a part of the results untaken, and how long it may
/// take over them all, before the download ends and gives up its turn.
const DOWNLOAD_QUIET: Duration = Duration::from_secs(60);
const DOWNLOAD_TIME: Duration = Duration::from_secs(15 * 60);
/// How long a download waits for its turn before saying so.
const DOWNLOAD_WAIT: Duration = Duration::from_secs(30);
/// How long the gateway may take to list batches or answer about one.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long it may take to cancel or delete a batch.
const CHANGE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long it may take to take a spreadsheet's file or start its batch.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// How long one results file may take to download.
const RESULTS_TIMEOUT: Duration = Duration::from_secs(600);
/// How long the reason in a refused answer is waited for.
const REASON_TIMEOUT: Duration = Duration::from_secs(5);
/// How long Chat keeps a batch's rows; the gateway keeps batches 30 days.
const KEEP_DAYS: i32 = 35;
/// How long a start waits for its turn to read a spreadsheet before saying so.
const READING_WAIT: Duration = Duration::from_secs(30);
/// Deadlines a person may choose.
const WINDOWS: &[&str] = &["24h", "3d", "7d"];
/// The gateway lists 100 batches a page; the page shows up to this many pages.
const LIST_PAGES: usize = 5;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route(
            "/api/batches",
            // `create` reads its own body, after sign-in, up to MAX_BODY.
            get(list).post(create),
        )
        .route("/api/batches/{id}", patch(update).delete(remove))
        .route("/api/batches/{id}/cancel", post(cancel))
        .route("/api/batches/{id}/results", get(results))
        .with_state(state)
}

fn gateway(state: &AppState) -> Result<&Gateway, ApiError> {
    state
        .gateway
        .as_ref()
        .ok_or_else(crate::gateway::not_configured)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A gateway answer that isn't a success, as the person should read it: the
/// gateway's own words for a request it refused, the usual mapping otherwise.
async fn refused(response: reqwest::Response) -> ApiError {
    let status = response.status().as_u16();
    match status {
        400 | 404 | 409 | 413 | 422 => {
            let body = tokio::time::timeout(REASON_TIMEOUT, response.bytes())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let message = reason(&body).unwrap_or_else(|| match status {
                404 => "Not found".into(),
                413 => "The spreadsheet is too large for one batch".into(),
                _ => "The gateway refused this batch".into(),
            });
            let code = match status {
                404 => StatusCode::NOT_FOUND,
                409 => StatusCode::CONFLICT,
                413 => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::BAD_REQUEST,
            };
            ApiError::new(code, message)
        }
        _ => upstream_error(response).await,
    }
}

/// A gateway call that must succeed: anything else is refused as the person should
/// read it.
async fn call(
    gw: &Gateway,
    user: &Identity,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, ApiError> {
    let response = gw.send(user, request).await?;
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(refused(response).await)
    }
}

async fn json_of(response: reqwest::Response) -> Result<Value, ApiError> {
    let bytes = crate::http::read_capped(response, 8 * 1024 * 1024)
        .await
        .map_err(|read| match read {
            crate::http::Read::Closed => crate::gateway::unavailable(),
            crate::http::Read::TooLarge => {
                ApiError::upstream("The results are too large to put together here")
            }
        })?;
    serde_json::from_slice(&bytes).map_err(|_| crate::gateway::unavailable())
}

/// What Chat kept about a batch it started.
struct Source {
    name: String,
    file_name: String,
    row_count: i32,
}

fn time(v: &Value) -> Option<String> {
    v.as_i64()
        .and_then(|t| Utc.timestamp_opt(t, 0).single())
        .map(|t: DateTime<Utc>| t.to_rfc3339())
}

/// The tags and name a person gave a batch.
#[derive(Default, Clone)]
struct Label {
    name: Option<String>,
    tags: Vec<String>,
}

/// A gateway batch object as the page reads it.
fn entry(b: &Value, source: Option<&Source>, label: Option<&Label>) -> Value {
    let counts = &b["request_counts"];
    let n = |k: &str| counts[k].as_i64().unwrap_or(0);
    let finished = ["completed_at", "failed_at", "expired_at", "cancelled_at"]
        .iter()
        .find_map(|k| time(&b[*k]));
    let error = b["errors"]["data"][0]["message"].as_str().map(|m| {
        match b["errors"]["data"][0]["line"].as_i64() {
            Some(line) => format!("Line {line}: {m}"),
            None => m.to_string(),
        }
    });
    let name = label
        .and_then(|l| l.name.clone())
        .or_else(|| source.map(|s| s.name.clone()))
        .or_else(|| b["metadata"]["name"].as_str().map(String::from))
        .unwrap_or_else(|| b["id"].as_str().unwrap_or_default().to_string());
    json!({
        "id": b["id"],
        "name": name,
        "model": b["obleth"]["model"].as_str().unwrap_or_default(),
        "status": b["status"],
        "total": n("total"),
        "completed": n("completed"),
        "failed": n("failed"),
        "createdAt": time(&b["created_at"]),
        "inProgressAt": time(&b["in_progress_at"]),
        "finishedAt": finished,
        "deadlineAt": time(&b["obleth"]["deadline_at"]).or_else(|| time(&b["expires_at"])),
        "lastProgressAt": time(&b["obleth"]["last_progress_at"]),
        "waiting": b["obleth"]["waiting"].as_str() == Some("capacity"),
        "window": b["completion_window"],
        "error": error,
        "fileName": source.map(|s| s.file_name.clone()),
        "rows": source.map(|s| s.row_count),
        "fromChat": source.is_some(),
        "tags": label.map(|l| l.tags.clone()).unwrap_or_default(),
    })
}

async fn labels(
    state: &AppState,
    user: Uuid,
    ids: &[String],
) -> Result<HashMap<String, Label>, ApiError> {
    let rows: Vec<(String, Option<String>, Vec<String>)> = sqlx::query_as(
        "SELECT batch_id, name, tags FROM batch_labels
         WHERE user_id = $1 AND batch_id = ANY($2)",
    )
    .bind(user)
    .bind(ids)
    .fetch_all(&state.store.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, tags)| (id, Label { name, tags }))
        .collect())
}

/// One batch as the page reads it, with what Chat kept about it.
async fn entry_for(state: &AppState, user: Uuid, b: &Value) -> Result<Value, ApiError> {
    let id = b["id"].as_str().unwrap_or_default().to_string();
    let ids = std::slice::from_ref(&id);
    let kept = sources(state, user, ids).await?;
    let label = labels(state, user, ids).await?;
    Ok(entry(b, kept.get(&id), label.get(&id)))
}

async fn sources(
    state: &AppState,
    user: Uuid,
    ids: &[String],
) -> Result<HashMap<String, Source>, ApiError> {
    let rows: Vec<(String, String, String, i32)> = sqlx::query_as(
        "SELECT batch_id, name, file_name, row_count FROM batch_sources
         WHERE user_id = $1 AND batch_id = ANY($2)",
    )
    .bind(user)
    .bind(ids)
    .fetch_all(&state.store.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, file_name, row_count)| {
            (
                id,
                Source {
                    name,
                    file_name,
                    row_count,
                },
            )
        })
        .collect())
}

/// The person's batches, newest first, with their progress.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    /// `active`: one page of the batches still running, for the progress poll.
    status: Option<String>,
    /// The last batch of the previous page: the next page continues after it.
    after: Option<String>,
}

async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, false).await?;
    let gw = gateway(&state)?;
    let active_only = match query.status.as_deref() {
        None => false,
        Some("active") => true,
        Some(_) => return Err(ApiError::bad("status can only be active")),
    };
    if query.after.as_deref().is_some_and(|after| !valid_id(after)) {
        return Err(ApiError::bad("Unknown batch cursor"));
    }
    let pages = if active_only { 1 } else { LIST_PAGES };
    let mut list: Vec<Value> = Vec::new();
    let mut more = false;
    for page in 0..pages {
        let after = list
            .last()
            .and_then(|b| b["id"].as_str())
            .map(String::from)
            .or_else(|| query.after.clone());
        let path = match after {
            Some(after) => format!("v1/batches?limit=100&after={after}"),
            None => "v1/batches?limit=100".to_string(),
        };
        let request = gw.http().get(gw.url(&path)).timeout(LOOKUP_TIMEOUT);
        let response = gw.send(&user, request).await?;
        // A gateway without batches (another kind, an older one, or turned off).
        if page == 0 && matches!(response.status().as_u16(), 404 | 405 | 501) {
            return Ok(Json(json!({"available": false, "batches": []})));
        }
        if !response.status().is_success() {
            return Err(refused(response).await);
        }
        let data = json_of(response).await?;
        let got = data["data"].as_array().cloned().unwrap_or_default();
        more = data["has_more"].as_bool().unwrap_or(false) && !got.is_empty();
        list.extend(got);
        if !more {
            break;
        }
    }
    if active_only {
        list.retain(|b| is_active(b["status"].as_str()));
        more = false;
    }
    let next_after = page_cursor(&list, more);
    let ids: Vec<String> = list
        .iter()
        .filter_map(|b| b["id"].as_str().map(String::from))
        .collect();
    let kept = sources(&state, user.id, &ids).await?;
    let label = labels(&state, user.id, &ids).await?;
    let batches: Vec<Value> = list
        .iter()
        .map(|b| {
            let id = b["id"].as_str().unwrap_or_default();
            entry(b, kept.get(id), label.get(id))
        })
        .collect();
    Ok(Json(
        json!({"available": true, "batches": batches, "more": more, "nextAfter": next_after}),
    ))
}

/// A batch the gateway is still working on (or stopping).
fn is_active(status: Option<&str>) -> bool {
    matches!(
        status,
        Some("validating" | "in_progress" | "finalizing" | "cancelling")
    )
}

/// Where the next page starts: the last batch listed, when more follow.
fn page_cursor(list: &[Value], more: bool) -> Option<String> {
    if !more {
        return None;
    }
    list.last().and_then(|b| b["id"].as_str()).map(String::from)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewBatch {
    name: String,
    model: String,
    #[serde(default)]
    system: String,
    template: String,
    #[serde(deserialize_with = "capped::columns")]
    columns: Vec<String>,
    #[serde(deserialize_with = "capped::rows")]
    rows: Vec<Vec<String>>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    file_name: String,
}

/// Reads the spreadsheet no further than a batch may hold, so a body of millions
/// of rows or cells is refused while it is parsed rather than after it is built.
mod capped {
    use super::{MAX_COLUMNS, MAX_ROWS};
    use serde::de::{Deserialize, Deserializer, Error, SeqAccess, Visitor};
    use std::fmt;

    pub const TOO_MANY_ROWS: &str = "too many rows";
    pub const TOO_MANY_COLUMNS: &str = "too many columns";

    struct Cells;
    impl<'de> Visitor<'de> for Cells {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list of text cells")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(cell) = seq.next_element::<String>()? {
                if out.len() >= MAX_COLUMNS {
                    return Err(A::Error::custom(TOO_MANY_COLUMNS));
                }
                out.push(cell);
            }
            Ok(out)
        }
    }

    struct Row(Vec<String>);
    impl<'de> Deserialize<'de> for Row {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_seq(Cells).map(Row)
        }
    }

    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = Vec<Vec<String>>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list of rows")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(Row(row)) = seq.next_element()? {
                if out.len() >= MAX_ROWS {
                    return Err(A::Error::custom(TOO_MANY_ROWS));
                }
                out.push(row);
            }
            Ok(out)
        }
    }

    pub fn columns<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
        d.deserialize_seq(Cells)
    }

    pub fn rows<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Vec<String>>, D::Error> {
        d.deserialize_seq(Rows)
    }
}

/// The batch a browser sent, or why it cannot be one.
fn parse(body: &[u8]) -> Result<NewBatch, ApiError> {
    serde_json::from_slice(body).map_err(|error| {
        let message = error.to_string();
        if message.starts_with(capped::TOO_MANY_ROWS) {
            ApiError::bad(format!("A batch can hold up to {MAX_ROWS} rows"))
        } else if message.starts_with(capped::TOO_MANY_COLUMNS) {
            ApiError::bad(format!("The spreadsheet needs 1 to {MAX_COLUMNS} columns"))
        } else {
            ApiError::bad("The batch could not be read")
        }
    })
}

/// `template` with each `{column}` replaced by that column's value in `row`.
/// Braces around anything that isn't a column stay as they are. None once the
/// prompt would pass `limit` characters: a template can name a long cell thousands
/// of times, so the prompt is never built past what a row may send.
pub fn render(
    template: &str,
    columns: &HashMap<&str, usize>,
    row: &[String],
    limit: usize,
) -> Option<String> {
    let mut out = String::with_capacity(template.len() + 64);
    let mut left = limit;
    let mut push = |out: &mut String, text: &str| {
        left = left.checked_sub(text.chars().count())?;
        out.push_str(text);
        Some(())
    };
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        push(&mut out, &rest[..open])?;
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if columns.contains_key(&after[..close]) => {
                let i = columns[&after[..close]];
                push(&mut out, row.get(i).map(String::as_str).unwrap_or(""))?;
                rest = &after[close + 1..];
            }
            _ => {
                push(&mut out, "{")?;
                rest = after;
            }
        }
    }
    push(&mut out, rest)?;
    Some(out)
}

/// Placeholders in `template` that name no column.
pub fn unknown_placeholders(template: &str, columns: &HashMap<&str, usize>) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) => {
                let name = &after[..close];
                if !name.is_empty()
                    && name.len() <= MAX_COLUMN_NAME
                    && !name.contains('{')
                    && !columns.contains_key(name)
                    && !found.iter().any(|f| f == name)
                {
                    found.push(name.to_string());
                }
                rest = &after[close + 1..];
            }
            None => break,
        }
    }
    found
}

fn custom_id(row: usize) -> String {
    format!("row-{}", row + 1)
}

fn row_of(custom_id: &str) -> Option<usize> {
    custom_id
        .strip_prefix("row-")
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| n.checked_sub(1))
}

/// The JSONL input file for `batch`: one chat request per row that isn't blank.
fn input_file(batch: &NewBatch) -> Result<(Vec<u8>, usize), ApiError> {
    let columns: HashMap<&str, usize> = batch
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| (c.as_str(), i))
        .collect();
    let mut out = Vec::new();
    let mut sent = 0;
    for (i, row) in batch.rows.iter().enumerate() {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let prompt = render(&batch.template, &columns, row, MAX_PROMPT * 4).ok_or_else(|| {
            ApiError::bad(format!(
                "Row {} makes a prompt longer than {} characters",
                i + 1,
                MAX_PROMPT * 4
            ))
        })?;
        let mut messages = Vec::new();
        if !batch.system.trim().is_empty() {
            messages.push(json!({"role": "system", "content": batch.system}));
        }
        messages.push(json!({"role": "user", "content": prompt}));
        let line = json!({
            "custom_id": custom_id(i),
            "method": "POST",
            "url": "/v1/chat/completions",
            "body": {"model": batch.model, "messages": messages},
        });
        serde_json::to_writer(&mut out, &line).map_err(|_| ApiError::internal())?;
        out.push(b'\n');
        sent += 1;
        if out.len() > MAX_FILE {
            return Err(ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "The prompts add up to more than one batch can hold. Split the spreadsheet.",
            ));
        }
    }
    if sent == 0 {
        return Err(ApiError::bad("Every row is blank"));
    }
    Ok((out, sent))
}

fn check(batch: &mut NewBatch) -> Result<(), ApiError> {
    batch.name = batch.name.trim().chars().take(MAX_NAME).collect();
    if batch.name.is_empty() {
        batch.name = "Batch".into();
    }
    batch.file_name = batch.file_name.trim().chars().take(255).collect();
    if !valid_model(&batch.model) || batch.model == "auto" {
        return Err(ApiError::bad("Choose a model for the batch"));
    }
    if batch.template.trim().is_empty() {
        return Err(ApiError::bad("Write the prompt each row is sent with"));
    }
    if batch.template.chars().count() > MAX_PROMPT || batch.system.chars().count() > MAX_PROMPT {
        return Err(ApiError::bad(format!(
            "The prompt and instructions can each be up to {MAX_PROMPT} characters"
        )));
    }
    if batch.columns.is_empty() || batch.columns.len() > MAX_COLUMNS {
        return Err(ApiError::bad(format!(
            "The spreadsheet needs 1 to {MAX_COLUMNS} columns"
        )));
    }
    let mut seen = HashSet::new();
    for c in &batch.columns {
        if c.is_empty() || c.chars().count() > MAX_COLUMN_NAME {
            return Err(ApiError::bad(format!(
                "Column names must be 1 to {MAX_COLUMN_NAME} characters"
            )));
        }
        if !seen.insert(c.as_str()) {
            return Err(ApiError::bad(format!("Two columns are named \"{c}\"")));
        }
    }
    if batch.rows.is_empty() {
        return Err(ApiError::bad("The spreadsheet has no rows"));
    }
    if batch.rows.len() > MAX_ROWS {
        return Err(ApiError::bad(format!(
            "A batch can hold up to {MAX_ROWS} rows; this one has {}",
            batch.rows.len()
        )));
    }
    let width = batch.columns.len();
    for (i, row) in batch.rows.iter_mut().enumerate() {
        row.resize(width, String::new());
        if let Some(cell) = row.iter().find(|c| c.chars().count() > MAX_CELL) {
            let _ = cell;
            return Err(ApiError::bad(format!(
                "Row {} has a cell longer than {MAX_CELL} characters",
                i + 1
            )));
        }
    }
    match batch.window.as_deref() {
        None | Some("") => batch.window = Some("24h".into()),
        Some(w) if WINDOWS.contains(&w) => {}
        Some(_) => return Err(ApiError::bad("Choose a deadline of 24h, 3d or 7d")),
    }
    Ok(())
}

/// A multipart body with the purpose field and the file, as `/v1/files` takes it.
/// The upload as a multipart form: the head, the JSONL file as it is, and the
/// trailer, sent one after the other so the file is never copied into a body.
fn multipart(boundary: &str, file: Vec<u8>) -> reqwest::Body {
    let [head, tail] = multipart_parts(boundary);
    let parts = [head, file, tail].map(Ok::<_, std::convert::Infallible>);
    reqwest::Body::wrap_stream(futures_util::stream::iter(parts))
}

/// What goes before and after the file in the form.
fn multipart_parts(boundary: &str) -> [Vec<u8>; 2] {
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"chat-batch.jsonl\"\r\n\
         Content-Type: application/jsonl\r\n\r\n"
    );
    [
        head.into_bytes(),
        format!("\r\n--{boundary}--\r\n").into_bytes(),
    ]
}

/// Removes batch rows older than Chat keeps them, a bounded number per call, for
/// every owner: the hourly retention sweep calls this, so rows of people who never
/// open the Batches page go too.
pub(crate) async fn expire(tx: &mut Transaction<'_, Postgres>) -> Result<u64, sqlx::Error> {
    let mut removed = 0;
    for (table, stamp, key) in [
        ("batch_sources", "created_at", "batch_id"),
        ("batch_labels", "updated_at", "user_id, batch_id"),
    ] {
        removed += sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE ({key}) IN (SELECT {key} FROM {table}
             WHERE {stamp} < NOW() - make_interval(days => $1) ORDER BY {stamp} LIMIT 200 FOR UPDATE SKIP LOCKED)"
        )))
        .bind(KEEP_DAYS)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    }
    Ok(removed)
}

fn gzip_rows(rows: &[Vec<String>]) -> Result<Vec<u8>, ApiError> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    serde_json::to_writer(&mut gz, rows).map_err(|_| ApiError::internal())?;
    gz.finish().map_err(|_| ApiError::internal())
}

fn gunzip_rows(bytes: &[u8]) -> Option<Vec<Vec<String>>> {
    let mut text = Vec::new();
    // What Chat stored, from a body of at most MAX_BODY.
    GzDecoder::new(bytes)
        .take(2 * MAX_BODY as u64)
        .read_to_end(&mut text)
        .ok()?;
    serde_json::from_slice(&text).ok()
}

/// Starts a batch from a spreadsheet's rows and a prompt. The body is read only
/// after sign-in is checked, since it may be up to 96 MB.
async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Body,
) -> Result<Json<Value>, ApiError> {
    let (user, body) =
        crate::error::admitted(body, state.auth.require(&headers, true).await).await?;
    let gw = gateway(&state)?;
    // Two spreadsheets are read and sent at a time; a third waits its turn holding no
    // memory, and says so instead of hanging when the turn does not come.
    let _turn = tokio::time::timeout(READING_WAIT, READING.acquire())
        .await
        .map_err(|_| {
            ApiError::unavailable("Other spreadsheets are being started. Try again in a moment.")
        })?
        .map_err(|_| ApiError::internal())?;
    let body =
        crate::error::upload(body, MAX_BODY, "Choose a spreadsheet of 96 MB or less").await?;
    // Parsing, checking, rendering the requests and packing the rows walk the whole
    // spreadsheet: off the async workers, in one go.
    let prepared = tokio::task::spawn_blocking(move || {
        let mut batch = parse(&body)?;
        drop(body);
        check(&mut batch)?;
        let (file, _sent) = input_file(&batch)?;
        let rows = gzip_rows(&batch.rows)?;
        Ok::<_, ApiError>((batch, file, rows))
    })
    .await
    .map_err(|_| ApiError::internal())??;
    let (batch, file, rows) = prepared;
    // The person must be allowed this model now, as for a message of their own: one
    // an administrator turned off, left unpublished or kept for other groups is refused.
    crate::models::resolve_request(
        &state.store.pool,
        gw,
        &user,
        &batch.model,
        crate::models::ParameterOverrides::default(),
    )
    .await?;

    let boundary = format!("chatbatch{}", Uuid::new_v4().simple());
    let uploaded = call(
        gw,
        &user,
        gw.http()
            .post(gw.url("v1/files"))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .timeout(UPLOAD_TIMEOUT)
            .body(multipart(&boundary, file)),
    )
    .await?;
    let file_id = json_of(uploaded).await?["id"]
        .as_str()
        .map(String::from)
        .ok_or_else(crate::gateway::unavailable)?;

    let created = call(
        gw,
        &user,
        gw.http()
            .post(gw.url("v1/batches"))
            .timeout(UPLOAD_TIMEOUT)
            .json(&json!({
                "input_file_id": file_id,
                "endpoint": "/v1/chat/completions",
                "completion_window": batch.window,
                "metadata": {"name": batch.name, "source": "chat"},
            })),
    )
    .await?;
    let created = json_of(created).await?;
    let id = created["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or_else(crate::gateway::unavailable)?
        .to_string();

    sqlx::query(
        "INSERT INTO batch_sources
           (batch_id, user_id, name, model, file_name, columns, rows, row_count, system_prompt, template)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT (batch_id) DO NOTHING",
    )
    .bind(&id)
    .bind(user.id)
    .bind(&batch.name)
    .bind(&batch.model)
    .bind(&batch.file_name)
    .bind(json!(batch.columns))
    .bind(rows)
    .bind(batch.rows.len() as i32)
    .bind(&batch.system)
    .bind(&batch.template)
    .execute(&state.store.pool)
    .await?;
    tracing::info!(batch = %id, model = %batch.model, rows = batch.rows.len(), "batch started from Chat");
    let source = Source {
        name: batch.name.clone(),
        file_name: batch.file_name.clone(),
        row_count: batch.rows.len() as i32,
    };
    Ok(Json(json!({"batch": entry(&created, Some(&source), None)})))
}

async fn cancel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, true).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found());
    }
    let gw = gateway(&state)?;
    let response = call(
        gw,
        &user,
        gw.http()
            .post(gw.url(&format!("v1/batches/{id}/cancel")))
            .timeout(CHANGE_TIMEOUT),
    )
    .await?;
    let b = json_of(response).await?;
    Ok(Json(
        json!({"batch": entry_for(&state, user.id, &b).await?}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelChange {
    /// A new name; an empty one goes back to the name the batch started with.
    name: Option<String>,
    tags: Option<Vec<String>>,
}

/// Renames a batch or sets its tags, for this person only.
async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(change): Json<LabelChange>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, true).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found());
    }
    let gw = gateway(&state)?;
    // Only a batch the person's gateway identity can see.
    let response = call(
        gw,
        &user,
        gw.http()
            .get(gw.url(&format!("v1/batches/{id}")))
            .timeout(LOOKUP_TIMEOUT),
    )
    .await?;
    let b = json_of(response).await?;
    let current = labels(&state, user.id, std::slice::from_ref(&id))
        .await?
        .remove(&id)
        .unwrap_or_default();
    let name = match change.name {
        Some(n) => {
            let n = n.trim();
            if n.chars().count() > MAX_NAME {
                return Err(ApiError::bad(format!(
                    "A name can be up to {MAX_NAME} characters"
                )));
            }
            (!n.is_empty()).then(|| n.to_string())
        }
        None => current.name,
    };
    let tags = match change.tags {
        Some(t) => crate::knowledge::saved::clean_tags(&t),
        None => current.tags,
    };
    if name.is_none() && tags.is_empty() {
        sqlx::query("DELETE FROM batch_labels WHERE user_id = $1 AND batch_id = $2")
            .bind(user.id)
            .bind(&id)
            .execute(&state.store.pool)
            .await?;
    } else {
        sqlx::query(
            "INSERT INTO batch_labels (user_id, batch_id, name, tags) VALUES ($1, $2, $3, $4)
             ON CONFLICT (user_id, batch_id)
             DO UPDATE SET name = EXCLUDED.name, tags = EXCLUDED.tags, updated_at = NOW()",
        )
        .bind(user.id)
        .bind(&id)
        .bind(&name)
        .bind(&tags)
        .execute(&state.store.pool)
        .await?;
    }
    Ok(Json(
        json!({"batch": entry_for(&state, user.id, &b).await?}),
    ))
}

/// Deletes a batch that has stopped: the gateway drops its requests, answers and
/// files, and Chat forgets its rows and labels.
async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, true).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found());
    }
    let gw = gateway(&state)?;
    let request = gw.http().delete(gw.url(&format!("v1/batches/{id}")));
    let response = gw.send(&user, request.timeout(CHANGE_TIMEOUT)).await?;
    let status = response.status().as_u16();
    if !response.status().is_success() && !matches!(status, 404 | 405) {
        return Err(refused(response).await);
    }
    if !response.status().is_success() {
        // Gone already, or a gateway that can't delete batches: tell them apart.
        let request = gw.http().get(gw.url(&format!("v1/batches/{id}")));
        let still = gw.send(&user, request.timeout(LOOKUP_TIMEOUT)).await?;
        if still.status().is_success() {
            return Err(ApiError::new(
                StatusCode::NOT_IMPLEMENTED,
                "This gateway can't delete batches yet",
            ));
        }
    }
    for table in ["batch_sources", "batch_labels"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} WHERE user_id = $1 AND batch_id = $2"
        )))
        .bind(user.id)
        .bind(&id)
        .execute(&state.store.pool)
        .await?;
    }
    tracing::info!(batch = %id, "batch deleted from Chat");
    Ok(Json(json!({"id": id, "deleted": true})))
}

/// One finished request: its answer, or what went wrong.
#[derive(Default, Clone)]
struct Outcome {
    answer: String,
    status: &'static str,
    error: String,
}

/// The answer text of an output line, or the error of an error-file line.
fn outcome_of(line: &Value) -> Outcome {
    let body = &line["response"]["body"];
    let code = line["response"]["status_code"].as_i64().unwrap_or(0);
    if line["error"].is_null() && (200..300).contains(&code) {
        let answer = body["choices"][0]["message"]["content"]
            .as_str()
            .or_else(|| body["choices"][0]["text"].as_str())
            .unwrap_or_default()
            .to_string();
        return Outcome {
            answer,
            status: "done",
            error: String::new(),
        };
    }
    let code_name = line["error"]["code"].as_str().unwrap_or_default();
    let message = line["error"]["message"]
        .as_str()
        .or_else(|| body["error"]["message"].as_str())
        .map(String::from)
        .unwrap_or_else(|| format!("The model answered with status {code}"));
    let status = match code_name {
        "batch_expired" => "ran out of time",
        // The gateway names a row a cancel stopped by its status.
        "cancelled" | "batch_cancelled" => "cancelled",
        _ => "failed",
    };
    Outcome {
        answer: String::new(),
        status,
        error: message,
    }
}

fn parse_line(line: &[u8], into: &mut HashMap<String, Outcome>) {
    if line.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    if let Ok(v) = serde_json::from_slice::<Value>(line) {
        if let Some(id) = v["custom_id"].as_str() {
            into.insert(id.to_string(), outcome_of(&v));
        }
    }
}

/// Reads a results file a line at a time as it arrives, keeping each line's answer
/// and not the file. `left` is what the download may still read.
async fn read_outcomes(
    response: reqwest::Response,
    left: &mut usize,
    into: &mut HashMap<String, Outcome>,
) -> Result<(), ApiError> {
    use futures_util::StreamExt;
    let mut stream = response.bytes_stream();
    let mut line: Vec<u8> = Vec::new();
    while let Some(part) = stream.next().await {
        let part = part.map_err(|_| crate::gateway::unavailable())?;
        *left = left
            .checked_sub(part.len())
            .ok_or_else(|| ApiError::upstream("The results are too large to put together here"))?;
        let mut rest = &part[..];
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            line.extend_from_slice(&rest[..end]);
            parse_line(&line, into);
            line.clear();
            rest = &rest[end + 1..];
        }
        line.extend_from_slice(rest);
    }
    parse_line(&line, into);
    Ok(())
}

/// A batch's results as a spreadsheet, written a few hundred rows at a time as the
/// browser takes them, so the whole file is never held beside the answers it is
/// made from. Each answer is let go once its row is written.
struct Sheet {
    columns: Vec<String>,
    rows: std::vec::IntoIter<Vec<String>>,
    row: usize,
    outcomes: HashMap<String, Outcome>,
    /// The rows of a batch Chat has no spreadsheet for, by their ids.
    loose: std::vec::IntoIter<String>,
    pending: &'static str,
    started: bool,
    _turn: tokio::sync::SemaphorePermit<'static>,
}

/// The parts as a response body, written by a task of their own. A reader that stops
/// taking them for `quiet`, or is not done within `whole`, has the download cut off,
/// and with it what `parts` holds: its turn and the answers still in memory.
fn paced(
    parts: impl Iterator<Item = String> + Send + 'static,
    quiet: Duration,
    whole: Duration,
) -> impl futures_util::Stream<Item = std::io::Result<axum::body::Bytes>> + Send {
    // None marks the end, so a download cut short is not taken for a finished one.
    let (send, taken) = tokio::sync::mpsc::channel::<Option<String>>(1);
    tokio::spawn(async move {
        let _ = tokio::time::timeout(whole, async {
            for part in parts.map(Some).chain([None]) {
                if !matches!(
                    tokio::time::timeout(quiet, send.send(part)).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
        })
        .await;
    });
    futures_util::stream::unfold((taken, false), |(mut taken, done)| async move {
        if done {
            return None;
        }
        match taken.recv().await {
            Some(Some(part)) => Some((Ok(axum::body::Bytes::from(part)), (taken, false))),
            Some(None) => None,
            None => Some((
                Err(std::io::Error::other("the download took too long")),
                (taken, true),
            )),
        }
    })
}

impl Iterator for Sheet {
    type Item = String;
    fn next(&mut self) -> Option<String> {
        const ROWS: usize = 256;
        let mut out = String::new();
        if !self.started {
            self.started = true;
            // A UTF-8 byte order mark, so spreadsheet programs read accents and symbols.
            out.push('\u{feff}');
            let mut header: Vec<&str> = self.columns.iter().map(String::as_str).collect();
            if header.is_empty() && self.rows.len() == 0 {
                header.push("custom_id");
            }
            header.extend(["answer", "status", "error"]);
            csv_row(header, &mut out);
        }
        for row in self.rows.by_ref().take(ROWS) {
            let blank = row.iter().all(|c| c.trim().is_empty());
            let o = self
                .outcomes
                .remove(&custom_id(self.row))
                .unwrap_or(Outcome {
                    status: if blank {
                        "skipped (blank)"
                    } else {
                        self.pending
                    },
                    ..Outcome::default()
                });
            self.row += 1;
            let mut fields: Vec<&str> = (0..self.columns.len())
                .map(|c| row.get(c).map(String::as_str).unwrap_or(""))
                .collect();
            fields.extend([o.answer.as_str(), o.status, o.error.as_str()]);
            csv_row(fields, &mut out);
        }
        for id in self.loose.by_ref().take(ROWS) {
            if let Some(o) = self.outcomes.remove(&id) {
                csv_row([id.as_str(), &o.answer, o.status, &o.error], &mut out);
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// One CSV field, quoted when it needs to be. A cell that a spreadsheet would
/// read as a formula is written as text. A leading `-` starts a formula too,
/// but also a list item ("- first") and a negative number, which stay as they are.
pub fn csv_field(value: &str, out: &mut String) {
    let minus_formula = value.strip_prefix('-').is_some_and(|rest| {
        !rest.is_empty() && !rest.starts_with(char::is_whitespace) && value.parse::<f64>().is_err()
    });
    let formula = minus_formula || value.starts_with(['=', '+', '@', '\t', '\r']);
    let quote = formula || value.contains([',', '"', '\n', '\r']);
    if quote {
        out.push('"');
        if formula {
            out.push('\'');
        }
        for c in value.chars() {
            if c == '"' {
                out.push('"');
            }
            out.push(c);
        }
        out.push('"');
    } else {
        out.push_str(value);
    }
}

fn csv_row<'a>(fields: impl IntoIterator<Item = &'a str>, out: &mut String) {
    for (i, f) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        csv_field(f, out);
    }
    out.push_str("\r\n");
}

fn file_name_for(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let safe = safe.trim_matches('-');
    format!(
        "{}-results.csv",
        if safe.is_empty() { "batch" } else { safe }
    )
}

/// The results so far as a spreadsheet: the rows the batch came from with the
/// answer, its status and any error added. Works while the batch still runs.
async fn results(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let user = state.auth.require(&headers, false).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found());
    }
    let gw = gateway(&state)?;
    let batch = json_of(
        call(
            gw,
            &user,
            gw.http()
                .get(gw.url(&format!("v1/batches/{id}")))
                .timeout(LOOKUP_TIMEOUT),
        )
        .await?,
    )
    .await?;
    // Two at a time: a download holds its batch's answers until it is written out.
    let turn = tokio::time::timeout(DOWNLOAD_WAIT, DOWNLOADS.acquire())
        .await
        .map_err(|_| {
            ApiError::unavailable("Other results are being put together. Try again in a moment.")
        })?
        .map_err(|_| ApiError::internal())?;
    let mut outcomes = HashMap::new();
    let mut left = MAX_RESULTS;
    for errors in [false, true] {
        let path = if errors {
            format!("v1/batches/{id}/results?errors=true")
        } else {
            format!("v1/batches/{id}/results")
        };
        let response = call(
            gw,
            &user,
            gw.http().get(gw.url(&path)).timeout(RESULTS_TIMEOUT),
        )
        .await?;
        read_outcomes(response, &mut left, &mut outcomes).await?;
    }
    let source: Option<(String, Value, Vec<u8>)> = sqlx::query_as(
        "SELECT name, columns, rows FROM batch_sources WHERE batch_id = $1 AND user_id = $2",
    )
    .bind(&id)
    .bind(user.id)
    .fetch_optional(&state.store.pool)
    .await?;
    let running = matches!(
        batch["status"].as_str(),
        Some("validating" | "in_progress" | "finalizing")
    );
    let pending = if running { "waiting" } else { "not run" };

    let (name, columns, rows, loose) = match source {
        Some((name, columns, rows)) => {
            let columns: Vec<String> = serde_json::from_value(columns).unwrap_or_default();
            // Unpacked off the request threads: the rows can be most of 100 MB.
            let rows = tokio::task::spawn_blocking(move || gunzip_rows(&rows).unwrap_or_default())
                .await
                .map_err(|_| ApiError::internal())?;
            (name, columns, rows, vec![])
        }
        None => {
            let mut ids: Vec<String> = outcomes.keys().cloned().collect();
            ids.sort_by_key(|k| (row_of(k).unwrap_or(usize::MAX), k.to_string()));
            let name = batch["metadata"]["name"]
                .as_str()
                .unwrap_or(id.as_str())
                .to_string();
            (name, vec![], vec![], ids)
        }
    };
    // A name the person gave it names the file too.
    let name = labels(&state, user.id, std::slice::from_ref(&id))
        .await?
        .remove(&id)
        .and_then(|l| l.name)
        .unwrap_or(name);
    let sheet = Sheet {
        columns,
        rows: rows.into_iter(),
        row: 0,
        outcomes,
        loose: loose.into_iter(),
        pending,
        started: false,
        _turn: turn,
    };
    let body = axum::body::Body::from_stream(paced(sheet, DOWNLOAD_QUIET, DOWNLOAD_TIME));
    Ok((
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", file_name_for(&name)),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cols(names: &[&'static str]) -> HashMap<&'static str, usize> {
        names.iter().enumerate().map(|(i, c)| (*c, i)).collect()
    }

    /// The results spreadsheet is written a few hundred rows at a time, and comes
    /// out the same as if it had been written whole.
    #[test]
    fn results_are_written_in_parts_that_add_up() {
        let mut outcomes = HashMap::new();
        for line in [
            r#"{"custom_id":"row-1","response":{"status_code":200,"body":{"choices":[{"message":{"content":"=1+1"}}]}}}"#,
            r#"{"custom_id":"row-3","error":{"code":"batch_expired","message":"late"}}"#,
            "   ",
            "not json",
        ] {
            parse_line(line.as_bytes(), &mut outcomes);
        }
        assert_eq!(outcomes.len(), 2);
        let mut rows: Vec<Vec<String>> = vec![
            vec!["a".into(), "x,y".into()],
            vec![" ".into(), "".into()],
            vec!["c".into()],
        ];
        rows.extend((3..700).map(|i| vec![format!("r{i}"), String::new()]));
        let sheet = |outcomes: HashMap<String, Outcome>,
                     rows: Vec<Vec<String>>,
                     loose: Vec<String>| Sheet {
            columns: if rows.is_empty() {
                vec![]
            } else {
                vec!["word".into(), "note".into()]
            },
            rows: rows.into_iter(),
            row: 0,
            outcomes,
            loose: loose.into_iter(),
            pending: "waiting",
            started: false,
            _turn: DOWNLOADS.try_acquire().unwrap(),
        };
        let parts: Vec<String> = sheet(outcomes.clone(), rows, vec![]).collect();
        assert!(parts.len() >= 3, "{}", parts.len());
        let whole = parts.concat();
        let lines: Vec<&str> = whole.split("\r\n").collect();
        assert_eq!(lines[0], "\u{feff}word,note,answer,status,error");
        assert_eq!(lines[1], "a,\"x,y\",\"'=1+1\",done,");
        assert_eq!(lines[2], " ,,,skipped (blank),");
        assert_eq!(lines[3], "c,,,ran out of time,late");
        assert_eq!(lines[4], "r3,,,waiting,");
        assert_eq!(lines.len(), 702);
        // A batch Chat has no spreadsheet for lists its rows by id.
        let loose: String = sheet(outcomes, vec![], vec!["row-1".into(), "row-3".into()]).collect();
        assert_eq!(
            loose,
            "\u{feff}custom_id,answer,status,error\r\nrow-1,\"'=1+1\",done,\r\nrow-3,,ran out of time,late\r\n"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_download_nobody_takes_gives_up_what_it_holds() {
        use futures_util::StreamExt;
        struct Held {
            _held: std::sync::Arc<()>,
            at: usize,
        }
        impl Iterator for Held {
            type Item = String;
            fn next(&mut self) -> Option<String> {
                self.at += 1;
                (self.at <= 5).then(|| format!("part {}\n", self.at))
            }
        }
        let parts = |held: &std::sync::Arc<()>| Held {
            _held: held.clone(),
            at: 0,
        };
        // Taken promptly, it arrives whole and ends cleanly.
        let held = std::sync::Arc::new(());
        let all: Vec<_> = paced(
            parts(&held),
            Duration::from_secs(60),
            Duration::from_secs(900),
        )
        .collect()
        .await;
        assert_eq!(all.len(), 5);
        assert!(all.iter().all(Result::is_ok));
        // Left alone after its first part, it is let go and ends as cut off.
        let mut slow = Box::pin(paced(
            parts(&held),
            Duration::from_secs(60),
            Duration::from_secs(900),
        ));
        assert!(slow.next().await.unwrap().is_ok());
        tokio::time::sleep(Duration::from_secs(61)).await;
        assert_eq!(std::sync::Arc::strong_count(&held), 1);
        let mut rest = Vec::new();
        while let Some(part) = slow.next().await {
            rest.push(part);
        }
        assert!(rest.last().unwrap().is_err(), "{}", rest.len());
    }

    #[test]
    fn a_spreadsheet_is_refused_while_it_is_read() {
        let body = |columns: &str, rows: &str| {
            format!(
                r#"{{"name":"n","model":"m","template":"{{t}}","columns":{columns},"rows":{rows}}}"#
            )
        };
        let ok = parse(body(r#"["t"]"#, r#"[["a"],["b"]]"#).as_bytes())
            .unwrap_or_else(|e| panic!("{}", e.1));
        assert_eq!(ok.rows.len(), 2);

        let many_rows = format!("[{}[]]", "[],".repeat(MAX_ROWS));
        let error = parse(body(r#"["t"]"#, &many_rows).as_bytes())
            .err()
            .unwrap();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert!(error.1.contains("rows"), "{}", error.1);

        let wide = format!("[[{}\"x\"]]", "\"x\",".repeat(MAX_COLUMNS));
        let error = parse(body(r#"["t"]"#, &wide).as_bytes()).err().unwrap();
        assert!(error.1.contains("columns"), "{}", error.1);

        let error = parse(b"{").err().unwrap();
        assert_eq!(error.1, "The batch could not be read");
    }

    #[test]
    fn placeholders_take_the_row_values() {
        let c = cols(&["title", "abstract"]);
        let row = vec!["Gaudi".to_string(), "We measure {things}.".to_string()];
        let template = "Summarize {title}: {abstract} {missing} {";
        let whole = "Summarize Gaudi: We measure {things}. {missing} {";
        assert_eq!(render(template, &c, &row, 1000).as_deref(), Some(whole));
        // The limit is in characters, and a prompt of exactly that many is whole.
        let n = whole.chars().count();
        assert_eq!(render(template, &c, &row, n).as_deref(), Some(whole));
        assert_eq!(render(template, &c, &row, n - 1), None);
        assert_eq!(render("é{title}", &c, &row, 6).as_deref(), Some("éGaudi"));
        assert_eq!(
            unknown_placeholders("{title} {missing} {missing} {}", &c),
            vec!["missing".to_string()]
        );
    }

    /// A template that names one long cell thousands of times is refused once the
    /// prompt passes its limit, before the gigabytes it would come to are built.
    #[test]
    fn a_prompt_is_never_built_past_its_limit() {
        let batch = NewBatch {
            name: "b".into(),
            model: "m".into(),
            system: String::new(),
            template: "{a}".repeat(MAX_PROMPT / 3),
            columns: vec!["a".into()],
            rows: vec![vec!["x".repeat(MAX_CELL)]],
            window: None,
            file_name: "x.csv".into(),
        };
        let started = std::time::Instant::now();
        let error = input_file(&batch).err().unwrap();
        assert!(
            error.1.contains("Row 1 makes a prompt longer"),
            "{}",
            error.1
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn blank_rows_are_skipped_and_ids_follow_the_rows() {
        let mut b = NewBatch {
            name: " ".into(),
            model: "m".into(),
            system: "Be brief".into(),
            template: "Tag: {t}".into(),
            columns: vec!["t".into()],
            rows: vec![vec!["a".into()], vec!["  ".into()], vec!["c".into()]],
            window: None,
            file_name: "x.csv".into(),
        };
        check(&mut b).unwrap();
        assert_eq!(b.name, "Batch");
        assert_eq!(b.window.as_deref(), Some("24h"));
        let (file, sent) = input_file(&b).unwrap();
        assert_eq!(sent, 2);
        let lines: Vec<Value> = file
            .split(|c| *c == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect();
        assert_eq!(lines[0]["custom_id"], "row-1");
        assert_eq!(lines[1]["custom_id"], "row-3");
        assert_eq!(lines[1]["body"]["messages"][0]["content"], "Be brief");
        assert_eq!(lines[1]["body"]["messages"][1]["content"], "Tag: c");
        assert_eq!(row_of("row-3"), Some(2));
        assert_eq!(row_of("other"), None);
    }

    #[test]
    fn bad_batches_are_refused() {
        let base = || NewBatch {
            name: "n".into(),
            model: "m".into(),
            system: String::new(),
            template: "{t}".into(),
            columns: vec!["t".into()],
            rows: vec![vec!["a".into()]],
            window: None,
            file_name: String::new(),
        };
        assert!(check(&mut NewBatch {
            model: "auto".into(),
            ..base()
        })
        .is_err());
        assert!(check(&mut NewBatch {
            template: " ".into(),
            ..base()
        })
        .is_err());
        assert!(check(&mut NewBatch {
            columns: vec!["t".into(), "t".into()],
            ..base()
        })
        .is_err());
        assert!(check(&mut NewBatch {
            rows: vec![],
            ..base()
        })
        .is_err());
        assert!(check(&mut NewBatch {
            window: Some("1h".into()),
            ..base()
        })
        .is_err());
        let mut ragged = NewBatch {
            columns: vec!["t".into(), "u".into()],
            ..base()
        };
        check(&mut ragged).unwrap();
        assert_eq!(ragged.rows[0], vec!["a".to_string(), String::new()]);
    }

    #[test]
    fn outcomes_read_answers_and_errors() {
        let ok = json!({"custom_id": "row-1", "response": {"status_code": 200, "body": {"choices": [{"message": {"content": "Yes"}}]}}, "error": null});
        let o = outcome_of(&ok);
        assert_eq!((o.answer.as_str(), o.status), ("Yes", "done"));
        let bad = json!({"custom_id": "row-2", "response": {"status_code": 400, "body": {"error": {"message": "too long"}}}, "error": null});
        let o = outcome_of(&bad);
        assert_eq!((o.status, o.error.as_str()), ("failed", "too long"));
        let late = json!({"custom_id": "row-3", "response": null, "error": {"code": "batch_expired", "message": "late"}});
        assert_eq!(outcome_of(&late).status, "ran out of time");
        let stopped = json!({"custom_id": "row-4", "response": null, "error": {"code": "cancelled", "message": "cancelled"}});
        assert_eq!(outcome_of(&stopped).status, "cancelled");
    }

    #[test]
    fn csv_fields_are_quoted_and_formulas_disarmed() {
        let mut out = String::new();
        csv_row(
            ["plain", "a,b", "say \"hi\"", "=SUM(A1)", "- item"],
            &mut out,
        );
        assert_eq!(
            out,
            "plain,\"a,b\",\"say \"\"hi\"\"\",\"'=SUM(A1)\",- item\r\n"
        );
        let mut out = String::new();
        csv_row(["-2+3+cmd", "-SUM(A1)", "-5.2", "-", "-1e3"], &mut out);
        assert_eq!(out, "\"'-2+3+cmd\",\"'-SUM(A1)\",-5.2,-,-1e3\r\n");
        assert_eq!(
            file_name_for("Gene notes / v2"),
            "Gene-notes---v2-results.csv"
        );
        assert_eq!(file_name_for("///"), "batch-results.csv");
    }

    #[test]
    fn rows_survive_the_gzip_round_trip() {
        let rows = vec![vec!["é".to_string(), "2".to_string()]];
        assert_eq!(gunzip_rows(&gzip_rows(&rows).unwrap()).unwrap(), rows);
    }

    /// Rows of someone who never opens the Batches page are removed by the sweep.
    #[tokio::test]
    async fn old_batch_rows_expire_without_their_owner_listing() {
        let Some(db) = crate::test_support::Database::new().await else {
            return;
        };
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, username, display_name, role, password_hash) VALUES ($1, 'ana', 'Ana', 'user', 'x')")
            .bind(owner).execute(&db.pool).await.unwrap();
        for (id, age) in [("batch_old", 40), ("batch_new", 3)] {
            sqlx::query("INSERT INTO batch_sources (batch_id, user_id, name, model, columns, rows, row_count, template, created_at) VALUES ($1, $2, 'n', 'm', '[]', '', 0, 't', NOW() - make_interval(days => $3))")
                .bind(id).bind(owner).bind(age).execute(&db.pool).await.unwrap();
            sqlx::query("INSERT INTO batch_labels (user_id, batch_id, name, updated_at) VALUES ($1, $2, 'label', NOW() - make_interval(days => $3))")
                .bind(owner).bind(id).bind(age).execute(&db.pool).await.unwrap();
        }
        let mut tx = db.pool.begin().await.unwrap();
        assert_eq!(expire(&mut tx).await.unwrap(), 2);
        tx.commit().await.unwrap();
        let left: Vec<String> = sqlx::query_scalar(
            "SELECT batch_id FROM batch_sources UNION ALL SELECT batch_id FROM batch_labels",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(left, vec!["batch_new", "batch_new"]);
        db.close().await;
    }

    #[test]
    fn the_list_keeps_active_batches_and_names_where_the_next_page_starts() {
        let rows: Vec<Value> = [
            "validating",
            "in_progress",
            "completed",
            "cancelling",
            "failed",
            "finalizing",
        ]
        .iter()
        .enumerate()
        .map(|(i, status)| json!({"id": format!("batch_{i}"), "status": status}))
        .collect();
        let active: Vec<&str> = rows
            .iter()
            .filter(|b| is_active(b["status"].as_str()))
            .map(|b| b["id"].as_str().unwrap())
            .collect();
        assert_eq!(active, ["batch_0", "batch_1", "batch_3", "batch_5"]);
        assert_eq!(page_cursor(&rows, true).as_deref(), Some("batch_5"));
        assert_eq!(page_cursor(&rows, false), None);
        assert_eq!(page_cursor(&[], true), None);
    }

    #[tokio::test]
    async fn the_upload_is_a_multipart_form_sent_in_three_parts() {
        let [head, tail] = multipart_parts("B");
        let body = String::from_utf8([head, b"{}\n".to_vec(), tail].concat()).unwrap();
        assert!(body.starts_with(
            "--B\r\nContent-Disposition: form-data; name=\"purpose\"\r\n\r\nbatch\r\n--B\r\n"
        ));
        assert!(body.ends_with("{}\n\r\n--B--\r\n"));
        // The streamed body carries the same bytes.
        let streamed = multipart("B", b"{}\n".to_vec());
        let bytes = axum::body::to_bytes(axum::body::Body::new(streamed), 4096)
            .await
            .unwrap();
        assert_eq!(String::from_utf8(bytes.to_vec()).unwrap(), body);
    }

    /// A third start waits for a reading turn, and says so instead of hanging.
    #[tokio::test]
    async fn a_third_start_waits_for_its_turn() {
        let first = READING.acquire().await.unwrap();
        let second = READING.acquire().await.unwrap();
        let third = tokio::time::timeout(Duration::from_millis(100), READING.acquire()).await;
        assert!(
            third.is_err(),
            "a third reader got a turn while two held them"
        );
        drop(first);
        assert!(READING.try_acquire().is_ok());
        drop(second);
    }
}
