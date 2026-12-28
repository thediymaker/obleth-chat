//! Durable usage and distributed admission. The caller holds the same user row
//! lock as conversation creation, so replicas cannot oversubscribe a daily cap.
//! Token admission uses reported totals plus reserved output budgets. Missing
//! provider usage remains explicitly incomplete and is never reported as usage,
//! but admission charges an estimate so Stop or errors cannot skip the allowance.
use crate::audit::{self, Action, Target};
use crate::paging::PageQuery;
use crate::{auth::Role, error::ApiError, AppState};
use axum::{
    extract::{Path, Query, State},
    http::{Extensions, HeaderMap, StatusCode},
    routing::{get, put},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgArguments, PgRow},
    query::QueryAs,
    FromRow, PgConnection, PgPool, Postgres, Transaction,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, HashMap},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

const QUOTA_BASIS: &str =
    "reported tokens (estimated when a provider does not report them) plus reserved output tokens; requests include automatic follow-up suggestions";
/// Admission charge for a finished turn without reported usage: about four bytes
/// per token of context, plus streamed output (all of the reservation if unknown).
fn charge_estimate(output_bytes: &str) -> String {
    format!(
        "CEIL(context_bytes/4.0)::bigint+{}",
        output_estimate(output_bytes)
    )
}
fn output_estimate(output_bytes: &str) -> String {
    format!("LEAST(reserved_output_tokens,COALESCE(CEIL(({output_bytes})/4.0)::bigint,reserved_output_tokens))")
}
/// Both durable auxiliary leases outlast the whole task and its bounded cleanup.
pub const FOLLOW_UP_TIMEOUT: Duration = Duration::from_secs(60);
/// Output held back against the daily allowance for a reply with no output limit.
pub const UNCAPPED_RESERVATION: i32 = 8_192;
pub const FOLLOW_UP_LEASE_SECONDS: i64 = FOLLOW_UP_TIMEOUT.as_secs() as i64 + 15;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub daily_requests: Option<i64>,
    pub daily_tokens: Option<i64>,
    pub concurrent_requests: i64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            daily_requests: None,
            daily_tokens: None,
            concurrent_requests: 12,
        }
    }
}
fn merge(base: &mut Value, patch: &Value) {
    if let (Some(a), Some(b)) = (base.as_object_mut(), patch.as_object()) {
        for (k, v) in b {
            a.insert(k.clone(), v.clone());
        }
    }
}
fn validate_patch(value: &Value) -> Result<(), ApiError> {
    let Some(object) = value.as_object() else {
        return Err(ApiError::bad("Limits must be an object"));
    };
    for (key, value) in object {
        let valid = match key.as_str() {
            "dailyRequests" => {
                value.is_null() || value.as_i64().is_some_and(|n| (1..=1_000_000).contains(&n))
            }
            "dailyTokens" => {
                value.is_null()
                    || value
                        .as_i64()
                        .is_some_and(|n| (1..=1_000_000_000).contains(&n))
            }
            "concurrentRequests" => value.as_i64().is_some_and(|n| (1..=32).contains(&n)),
            _ => false,
        };
        if !valid {
            return Err(ApiError::bad("Use dailyRequests (null or 1–1,000,000), dailyTokens (null or 1–1,000,000,000), and concurrentRequests (1–32)"));
        }
    }
    Ok(())
}
fn resolved(defaults: Value, overrides: Value) -> Result<Limits, ApiError> {
    validate_patch(&defaults).map_err(|_| ApiError::internal())?;
    validate_patch(&overrides).map_err(|_| ApiError::internal())?;
    let mut value = json!(Limits::default());
    merge(&mut value, &defaults);
    merge(&mut value, &overrides);
    serde_json::from_value(value).map_err(|_| ApiError::internal())
}
async fn limits_in(db: &mut PgConnection, owner: Uuid) -> Result<Limits, ApiError> {
    let (defaults, overrides): (Value, Option<Value>) = sqlx::query_as(
        "SELECT s.limits, o.limits FROM site_limits s
         LEFT JOIN user_limit_overrides o ON o.user_id=$1 WHERE s.id=TRUE",
    )
    .bind(owner)
    .fetch_one(db)
    .await?;
    let overrides = overrides.unwrap_or_else(|| json!({}));
    resolved(defaults, overrides)
}
pub async fn effective_limits(pool: &PgPool, owner: Uuid) -> Result<Limits, ApiError> {
    limits_in(&mut *pool.acquire().await?, owner).await
}
/// Call after recovering expired conversation leases (which also releases abandoned
/// reservations), before setting the new active_generation. The caller must already
/// hold its owner's users row lock.
pub async fn reserve_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
) -> Result<(), ApiError> {
    // Interactive turns take priority over this owner's optional housekeeping.
    // The worker observes this revocation and closes its upstream within 1s.
    // Keep the admitted request in the ledger, and accept any actual usage later.
    sqlx::query(sqlx::AssertSqlSafe(format!("WITH preempted AS (UPDATE generation_usage SET status='interrupted',finished_at=NOW(),usage_complete=FALSE,charged_tokens={} WHERE user_id=$1 AND purpose='follow_up' AND status='reserved' RETURNING generation_id) UPDATE messages SET follow_ups_status='error',follow_ups_expires_at=NULL WHERE id IN (SELECT generation_id FROM preempted) AND follow_ups_status='pending'", charge_estimate("NULL"))))
        .bind(owner).execute(&mut **tx).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        None,
    )
    .await
}
/// Automatic suggestions are real, bounded requests charged to the same limits.
/// The caller holds the enabled owner's users row lock, as for primary turns.
pub async fn reserve_follow_up_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
) -> Result<(), ApiError> {
    if !(1..=256).contains(&max_tokens) {
        return Err(ApiError::bad(
            "Follow-up output must be between 1 and 256 tokens",
        ));
    }
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("follow_up", FOLLOW_UP_LEASE_SECONDS)),
    )
    .await
}
/// A worker agent's requests, on one row leased for `lease_seconds`. The caller
/// holds the enabled owner's users row lock. Workers run inside their turn, so they
/// count toward the daily limits but not the account's responses at once.
pub async fn reserve_agent_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    lease_seconds: i64,
) -> Result<(), ApiError> {
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("agent", lease_seconds)),
    )
    .await
}
/// A second opinion on a reply (see `compare`), on one row leased for
/// `lease_seconds`. The caller holds the enabled owner's users row lock. It runs
/// beside the chat, so it counts toward the daily limits but not the account's
/// responses at once.
pub async fn reserve_compare_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    lease_seconds: i64,
) -> Result<(), ApiError> {
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("compare", lease_seconds)),
    )
    .await
}
/// Writing a day of the project log, on one row leased for `lease_seconds`. The caller
/// holds the enabled owner's users row lock. It runs in the background, so it counts
/// toward the daily limits but not the account's responses at once.
pub async fn reserve_log_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    lease_seconds: i64,
) -> Result<(), ApiError> {
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("log", lease_seconds)),
    )
    .await
}
/// A notebook request (a source's guide, or something made from a notebook's
/// sources), on one row leased for `lease_seconds`. The caller holds the enabled
/// owner's users row lock. It runs in the background, so it counts toward the daily
/// limits but not the account's responses at once.
pub async fn reserve_notebook_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    lease_seconds: i64,
) -> Result<(), ApiError> {
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("notebook", lease_seconds)),
    )
    .await
}
/// A source check's reading of passages (see `check`), on one row leased for
/// `lease_seconds`. The caller holds the enabled owner's users row lock. It runs beside
/// the chat, so it counts toward the daily limits but not the account's responses at
/// once.
pub async fn reserve_check_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    lease_seconds: i64,
) -> Result<(), ApiError> {
    recover_in(tx, owner).await?;
    reserve_kind_in(
        tx,
        owner,
        generation,
        model,
        max_tokens,
        context_bytes,
        Some(("check", lease_seconds)),
    )
    .await
}
async fn reserve_kind_in(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    generation: Uuid,
    model: &str,
    max_tokens: i32,
    context_bytes: usize,
    leased: Option<(&str, i64)>,
) -> Result<(), ApiError> {
    if !(0..=crate::models::MAX_OUTPUT_TOKENS).contains(&max_tokens) {
        return Err(ApiError::bad(
            "The output limit must be 0 (the model's own) or up to 262,144 tokens",
        ));
    }
    // What the daily allowance holds back until the reply settles on its real usage:
    // its limit, or an estimate when it has none.
    let max_tokens = if max_tokens == 0 {
        UNCAPPED_RESERVATION
    } else {
        max_tokens.min(32_768)
    };
    let context_bytes =
        i64::try_from(context_bytes).map_err(|_| ApiError::bad("Context size is too large"))?;
    let limits = limits_in(tx, owner).await?;
    let active:i64=sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM conversations WHERE owner_id=$1 AND active_generation IS NOT NULL AND generation_expires>NOW()) + (SELECT COUNT(*) FROM generation_usage WHERE user_id=$1 AND status='reserved' AND purpose='follow_up' AND reservation_expires>NOW())").bind(owner).fetch_one(&mut **tx).await?;
    // A reply and its suggestions are the responses the limit counts. A turn's worker
    // agents and background work (a comparison, the project log, a notebook, a source
    // check) run inside or beside one, and would otherwise be refused while their own
    // turn is open.
    let counted = leased.is_none_or(|(purpose, _)| purpose == "follow_up");
    if counted && active >= limits.concurrent_requests {
        return Err(ApiError::too_many(format!("Your account allows {} responses at once. Stop or wait for a response before starting another.",limits.concurrent_requests)).with_code(crate::error::code::AT_ONCE));
    }
    let (requests,tokens,reserved):(i64,i64,i64)=sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT COUNT(*),COALESCE(SUM(COALESCE(charged_tokens,total_tokens)),0)::bigint,COALESCE(SUM(CASE WHEN status='reserved' AND {LIVE} THEN reserved_output_tokens ELSE 0 END),0)::bigint FROM generation_usage g WHERE user_id=$1 AND created_at >= (date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')"))).bind(owner).fetch_one(&mut **tx).await?;
    if limits.daily_requests.is_some_and(|limit| requests >= limit) {
        return Err(ApiError::too_many(
            "Your daily Chat request limit has been reached. It resets at 00:00 UTC.",
        )
        .with_code(crate::error::code::DAILY_ALLOWANCE));
    }
    if limits.daily_tokens.is_some_and(|limit| {
        tokens
            .saturating_add(reserved)
            .saturating_add(i64::from(max_tokens))
            > limit
    }) {
        return Err(ApiError::too_many("Your daily token allowance cannot reserve this output budget. Lower Maximum output tokens or wait until 00:00 UTC.").with_code(crate::error::code::DAILY_ALLOWANCE));
    }
    sqlx::query("INSERT INTO generation_usage(generation_id,user_id,reserved_output_tokens,context_bytes,purpose,reservation_expires,model)VALUES($1,$2,$3,$4,$5,CASE WHEN $6 THEN NOW()+make_interval(secs=>$7) ELSE NULL END,$8)").bind(generation).bind(owner).bind(i64::from(max_tokens)).bind(context_bytes).bind(leased.map_or("chat", |(purpose, _)| purpose)).bind(leased.is_some()).bind(leased.map_or(0, |(_, secs)| secs) as f64).bind(model).execute(&mut **tx).await?;
    Ok(())
}
/// Preserve the accepted request count but release abandoned token reservations.
/// Safe both from lease recovery and before admitting the next turn. Abandoned
/// turns are charged an estimate from their last checkpointed output.
pub async fn recover_in(tx: &mut Transaction<'_, Postgres>, owner: Uuid) -> Result<(), ApiError> {
    let charge = charge_estimate("SELECT OCTET_LENGTH(m.content)+OCTET_LENGTH(m.reasoning_content) FROM messages m WHERE m.generation_id=g.generation_id");
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE generation_usage g SET status='interrupted',finished_at=NOW(),usage_complete=FALSE,charged_tokens={charge} WHERE user_id=$1 AND status='reserved' AND NOT {LIVE}"))).bind(owner).execute(&mut **tx).await?;
    Ok(())
}
/// Settle a turn whose streamed output size is unknown; without reported usage,
/// admission charges its whole output reservation.
pub async fn finish_in(
    tx: &mut Transaction<'_, Postgres>,
    generation: Uuid,
    usage: Option<&Value>,
    status: &str,
) -> Result<(), ApiError> {
    finish_with_output_in(tx, generation, usage, status, None, Silent::Requests(0)).await
}

/// Requests of a turn whose provider reported no usage for them. They are charged an
/// estimate of what they sent, about four bytes per token.
#[derive(Clone, Copy, Debug)]
pub enum Silent {
    /// How many there were, each counted as large as the turn's first.
    Requests(u64),
    /// The size of all of them together.
    Bytes(u64),
}
/// `output_bytes` is the saved answer plus reasoning, used only when the
/// provider did not report a total.
pub async fn finish_with_output_in(
    tx: &mut Transaction<'_, Postgres>,
    generation: Uuid,
    usage: Option<&Value>,
    status: &str,
    output_bytes: Option<usize>,
    silent: Silent,
) -> Result<(), ApiError> {
    if !matches!(status, "completed" | "interrupted" | "error") {
        return Err(ApiError::bad("Invalid generation outcome"));
    }
    let counter = |key| {
        usage
            .and_then(|u| u.get(key))
            .and_then(Value::as_i64)
            .filter(|n| (0..=1_000_000_000).contains(n))
    };
    let prompt = counter("prompt_tokens");
    let completion = counter("completion_tokens");
    let reported = counter("total_tokens");
    let (requests, bytes) = match silent {
        Silent::Requests(n) => (n, 0),
        Silent::Bytes(n) => (0, n),
    };
    let whole = |n: u64| i64::try_from(n).unwrap_or(i64::MAX).min(1 << 40);
    let (requests, bytes) = (whole(requests), whole(bytes));
    let sum = prompt.zip(completion).map(|(a, b)| a + b);
    let total = match (reported, sum) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    let complete = prompt.is_some()
        && completion.is_some()
        && reported.is_some()
        && reported == sum
        // With silent requests the totals are only a part.
        && requests == 0
        && bytes == 0;
    let output_bytes = output_bytes.and_then(|n| i64::try_from(n).ok());
    // The token columns keep only what was reported. The allowance counts
    // `charged_tokens` when set: an estimate without a total, or the total plus an
    // estimate of the context each silent request sent. A turn without a total sent
    // one request at least, whether or not its silent ones were counted.
    let context = "CASE WHEN $9::bigint>0 THEN CEIL($9::bigint/4.0)::bigint ELSE GREATEST($8::bigint,1)*CEIL(context_bytes/4.0)::bigint END";
    let output = output_estimate("$7::bigint");
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE generation_usage SET status=CASE WHEN status='interrupted' THEN status ELSE $2 END,prompt_tokens=$3,completion_tokens=$4,total_tokens=$5,usage_complete=$6,charged_tokens=CASE WHEN $5::bigint IS NULL THEN {context}+{output} WHEN $8::bigint>0 OR $9::bigint>0 THEN $5::bigint+{context} END,finished_at=NOW() WHERE generation_id=$1 AND (status='reserved' OR (purpose='follow_up' AND status='interrupted' AND NOT usage_complete))"))).bind(generation).bind(status).bind(prompt).bind(completion).bind(total).bind(complete).bind(output_bytes).bind(requests).bind(bytes).execute(&mut **tx).await?;
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Counts {
    requests: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    total_tokens: i64,
    /// Requests that failed.
    errors: i64,
    /// Requests that ended early: a reply someone stopped, a follow-up suggestion the
    /// next message overtook, or a reservation whose lease lapsed. Not failures.
    stopped: i64,
    active_generations: i64,
    incomplete_usage: i64,
    reserved_tokens: i64,
}
impl Counts {
    fn add(&mut self, other: &Self) {
        self.requests += other.requests;
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
        self.total_tokens += other.total_tokens;
        self.errors += other.errors;
        self.stopped += other.stopped;
        self.active_generations += other.active_generations;
        self.incomplete_usage += other.incomplete_usage;
        self.reserved_tokens += other.reserved_tokens;
    }
}
/// A reservation still held: a chat turn its conversation still leases, or a follow-up,
/// worker, second-opinion, log, notebook or source check request inside its own lease. Rows aliased `g` in `generation_usage`.
macro_rules! live {
    () => {
        "((g.purpose='chat' AND EXISTS(SELECT 1 FROM conversations c WHERE c.active_generation=g.generation_id AND c.generation_expires>NOW())) OR (g.purpose IN ('follow_up','agent','compare','log','notebook','check') AND g.reservation_expires>NOW()))"
    };
}
const LIVE: &str = live!();
// Shared expressions keep daily, personal, and administrative totals consistent.
// The active-generation lookup uses the partial index in migration 007.
const AGGREGATES: &str = concat!(
    "
    COUNT(*) AS requests,
    COALESCE(SUM(prompt_tokens),0)::bigint AS prompt_tokens,
    COALESCE(SUM(completion_tokens),0)::bigint AS completion_tokens,
    COALESCE(SUM(total_tokens),0)::bigint AS total_tokens,
    COUNT(*) FILTER(WHERE status='error') AS errors,
    COUNT(*) FILTER(WHERE status='interrupted' OR
        (status='reserved' AND NOT ",
    live!(),
    ")) AS stopped,
    COUNT(*) FILTER(WHERE status='reserved' AND ",
    live!(),
    ") AS active_generations,
    COUNT(*) FILTER(WHERE NOT usage_complete AND (status<>'reserved' OR
        NOT ",
    live!(),
    ")) AS incomplete_usage,
    COALESCE(SUM(CASE WHEN status='reserved' AND ",
    live!(),
    "
        THEN reserved_output_tokens ELSE 0 END),0)::bigint AS reserved_tokens"
);
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Daily {
    date: String,
    /// Today's UTC date, by the database's clock.
    #[serde(skip)]
    today: String,
    #[serde(flatten)]
    #[sqlx(flatten)]
    counts: Counts,
}
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct ByModel {
    /// None for records from before models were recorded, whose chat is gone.
    model: Option<String>,
    #[serde(flatten)]
    #[sqlx(flatten)]
    counts: Counts,
}
/// The last 30 days by UTC day, oldest first.
async fn daily(pool: &PgPool, owner: Uuid) -> Result<Vec<Daily>, ApiError> {
    Ok(sqlx::query_as::<_,Daily>(sqlx::AssertSqlSafe(format!("SELECT to_char(g.created_at AT TIME ZONE 'UTC','YYYY-MM-DD') AS date,to_char(NOW() AT TIME ZONE 'UTC','YYYY-MM-DD') AS today,{AGGREGATES} FROM generation_usage g WHERE user_id=$1 AND created_at >= (date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '29 days' GROUP BY date ORDER BY date"))).bind(owner).fetch_all(pool).await?)
}
/// The last 30 days per model, most tokens first.
async fn by_model(pool: &PgPool, owner: Uuid) -> Result<Vec<ByModel>, ApiError> {
    Ok(sqlx::query_as::<_,ByModel>(sqlx::AssertSqlSafe(format!("SELECT g.model,{AGGREGATES} FROM generation_usage g WHERE user_id=$1 AND created_at >= (date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '29 days' GROUP BY g.model ORDER BY COALESCE(SUM(g.total_tokens),0) DESC LIMIT 20"))).bind(owner).fetch_all(pool).await?)
}
/// When this replica started, for the About card.
static STARTED: std::sync::LazyLock<DateTime<Utc>> = std::sync::LazyLock::new(Utc::now);
pub fn router(state: AppState) -> Router {
    std::sync::LazyLock::force(&STARTED);
    Router::new()
        .route("/api/usage", get(own_usage))
        .route("/api/usage/overview", get(own_overview))
        .route("/api/admin/usage", get(admin_usage))
        .route("/api/admin/usage/overview", get(admin_overview))
        .route("/api/admin/limits", get(get_limits).patch(save_limits))
        .route(
            "/api/admin/limits/{id}",
            put(save_override).delete(delete_override),
        )
        .route("/api/admin/health", get(health))
        .with_state(state)
}
async fn own_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, false).await?;
    let (daily, models, limits) = tokio::try_join!(
        daily(&state.store.pool, user.id),
        by_model(&state.store.pool, user.id),
        effective_limits(&state.store.pool, user.id)
    )?;
    let mut totals = Counts::default();
    for day in &daily {
        totals.add(&day.counts);
    }
    let today = daily
        .last()
        .filter(|day| day.date == day.today)
        .map(|day| day.counts.clone())
        .unwrap_or_default();
    Ok(Json(
        json!({"periodDays":30,"timezone":"UTC","quotaBasis":QUOTA_BASIS,"today":today,"totals":totals,"daily":daily,"byModel":models,"limits":limits}),
    ))
}
/// The time an overview covers: whole UTC days up to now, or today hour by hour.
#[derive(Clone, Copy)]
struct Span {
    days: i32,
    start: DateTime<Utc>,
}
impl Span {
    fn new(days: i32, now: DateTime<Utc>) -> Self {
        let today = now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc();
        Self {
            days,
            start: today - chrono::Duration::days(i64::from(days) - 1),
        }
    }
    fn step(self) -> &'static str {
        if self.days == 1 {
            "hour"
        } else {
            "day"
        }
    }
    fn buckets(self) -> usize {
        if self.days == 1 {
            24
        } else {
            self.days as usize
        }
    }
    /// A bucket's day (YYYY-MM-DD), or its hour (YYYY-MM-DDTHH) for one day.
    fn name(self, bucket: i32) -> String {
        if self.days == 1 {
            let at = self.start + chrono::Duration::hours(i64::from(bucket));
            at.format("%Y-%m-%dT%H").to_string()
        } else {
            let at = self.start + chrono::Duration::days(i64::from(bucket));
            at.format("%Y-%m-%d").to_string()
        }
    }
    /// A record's bucket, counted from the start ($1). A record that arrives as the day
    /// turns stays in the last one, so the buckets always add up to the totals.
    fn bucket_sql(self) -> String {
        let seconds = if self.days == 1 { 3600 } else { 86400 };
        format!(
            "LEAST(FLOOR(date_part('epoch',g.created_at-$1::timestamptz)/{seconds})::int,{})",
            self.buckets() - 1
        )
    }
    /// One row for each bucket, model and purpose with requests in `scope`.
    fn cells_sql(self, scope: &str) -> String {
        format!("SELECT {} AS bucket,g.model,g.purpose,MAX(g.created_at) FILTER(WHERE status='error') AS last_error,{AGGREGATES} FROM generation_usage g WHERE {scope} GROUP BY 1,2,3", self.bucket_sql())
    }
}
/// What one model did for one purpose in one bucket.
#[derive(FromRow)]
struct Cell {
    bucket: i32,
    model: Option<String>,
    purpose: String,
    last_error: Option<DateTime<Utc>>,
    #[sqlx(flatten)]
    counts: Counts,
}
/// The figures a chart draws, one of each for every bucket.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Line {
    tokens: Vec<i64>,
    requests: Vec<i64>,
    errors: Vec<i64>,
}
impl Line {
    fn new(buckets: usize) -> Self {
        Self {
            tokens: vec![0; buckets],
            requests: vec![0; buckets],
            errors: vec![0; buckets],
        }
    }
    fn add(&mut self, bucket: i32, counts: &Counts) {
        let bucket = bucket as usize;
        self.tokens[bucket] += counts.total_tokens;
        self.requests[bucket] += counts.requests;
        self.errors[bucket] += counts.errors;
    }
    /// What is left without another line. Never below zero, also when a request arrived
    /// between the two queries.
    fn less(&mut self, other: &Self) {
        for (ours, theirs) in [
            (&mut self.tokens, &other.tokens),
            (&mut self.requests, &other.requests),
            (&mut self.errors, &other.errors),
        ] {
            for (a, b) in ours.iter_mut().zip(theirs) {
                *a = (*a - b).max(0);
            }
        }
    }
}
/// One part of a stacked chart. The last part can stand for `other` smaller ones.
#[derive(Debug, PartialEq, Serialize)]
struct Split {
    /// None for the folded rest, and for records from before models were recorded.
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    other: Option<usize>,
    #[serde(flatten)]
    line: Line,
}
/// How many parts a chart shows by name before the rest is folded.
const SPLIT_PARTS: usize = 5;
/// The first five `parts` by name and, when there are more than five of `count`, the rest
/// of `all` as one.
fn split(parts: Vec<(Option<String>, Line)>, count: usize, mut all: Line) -> Vec<Split> {
    let mut out: Vec<Split> = parts
        .into_iter()
        .take(SPLIT_PARTS)
        .map(|(name, line)| Split {
            name,
            other: None,
            line,
        })
        .collect();
    if count > out.len() {
        for part in &out {
            all.less(&part.line);
        }
        out.push(Split {
            name: None,
            other: Some(count - out.len()),
            line: all,
        });
    }
    out
}
/// Everything one model, or one purpose, did in the period.
struct Group {
    name: Option<String>,
    counts: Counts,
    line: Line,
}
impl Group {
    /// Its row in a table: the name and the counts.
    fn row(&self) -> Value {
        let mut row = json!(self.counts);
        row["name"] = json!(self.name);
        row
    }
    /// Its row, with the tokens bucket by bucket.
    fn row_with_trend(&self) -> Value {
        let mut row = self.row();
        row["trend"] = json!(self.line.tokens);
        row
    }
}
/// The cells added up by model or by purpose, in the order the tables use: most tokens
/// first, then most requests, then by name.
fn group_by(cells: &[Cell], span: Span, name: fn(&Cell) -> Option<&String>) -> Vec<Group> {
    let mut groups: HashMap<Option<&String>, (Counts, Line)> = HashMap::new();
    for cell in cells {
        let (counts, line) = groups
            .entry(name(cell))
            .or_insert_with(|| (Counts::default(), Line::new(span.buckets())));
        counts.add(&cell.counts);
        line.add(cell.bucket, &cell.counts);
    }
    let mut groups: Vec<Group> = groups
        .into_iter()
        .map(|(name, (counts, line))| Group {
            name: name.cloned(),
            counts,
            line,
        })
        .collect();
    groups.sort_by(|a, b| {
        let key = |g: &Group| (Reverse(g.counts.total_tokens), Reverse(g.counts.requests));
        (key(a), a.name.is_none(), &a.name).cmp(&(key(b), b.name.is_none(), &b.name))
    });
    groups
}
fn by_model_of(cells: &[Cell], span: Span) -> Vec<Group> {
    group_by(cells, span, |cell| cell.model.as_ref())
}
fn by_purpose_of(cells: &[Cell], span: Span) -> Vec<Group> {
    group_by(cells, span, |cell| Some(&cell.purpose))
}
/// The whole period, bucket by bucket.
fn all_of(cells: &[Cell], span: Span) -> Line {
    let mut all = Line::new(span.buckets());
    for cell in cells {
        all.add(cell.bucket, &cell.counts);
    }
    all
}
/// Tokens read and tokens written, bucket by bucket.
fn per_bucket(cells: &[Cell], span: Span) -> Value {
    let (mut prompt, mut completion) = (vec![0; span.buckets()], vec![0; span.buckets()]);
    for cell in cells {
        prompt[cell.bucket as usize] += cell.counts.prompt_tokens;
        completion[cell.bucket as usize] += cell.counts.completion_tokens;
    }
    json!({"promptTokens": prompt, "completionTokens": completion})
}
fn split_groups(groups: &[Group], all: &Line) -> Vec<Split> {
    let parts = groups
        .iter()
        .take(SPLIT_PARTS)
        .map(|g| (g.name.clone(), g.line.clone()))
        .collect();
    split(parts, groups.len(), all.clone())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnQuery {
    days: Option<i32>,
    tz: Option<String>,
}
const OWN_PERIODS: [i32; 4] = [1, 7, 30, 90];
const OVERVIEW_MODELS: usize = 20;
/// A person's own usage over a period, for their usage page: totals, models and purposes,
/// each also bucket by bucket, the hours of the week they use Chat in their time zone, and
/// today against their limits. Reads only the signed-in person's records.
async fn own_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OwnQuery>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require(&headers, false).await?;
    let pool = &state.store.pool;
    let days = query.days.unwrap_or(30);
    if !OWN_PERIODS.contains(&days) {
        return Err(ApiError::bad("Choose 1, 7, 30 or 90 days"));
    }
    let zone = match query.tz.as_deref().unwrap_or("UTC") {
        "UTC" => "UTC".to_owned(),
        zone => crate::project_log::find_zone(pool, zone)
            .await?
            .ok_or_else(|| ApiError::bad("That is not a time zone this server knows"))?,
    };
    let span = Span::new(days, Utc::now());
    let cells_sql = span.cells_sql("g.created_at >= $1 AND g.user_id=$2");
    let (cells, hours, limits) = tokio::try_join!(
        async {
            Ok(
                sqlx::query_as::<_, Cell>(sqlx::AssertSqlSafe(cells_sql.as_str()))
                    .bind(span.start)
                    .bind(user.id)
                    .fetch_all(pool)
                    .await?,
            )
        },
        hours_of_week(pool, user.id, span.start, &zone),
        effective_limits(pool, user.id)
    )?;
    let (models, purposes) = (by_model_of(&cells, span), by_purpose_of(&cells, span));
    let all = all_of(&cells, span);
    let (mut totals, mut today) = (Counts::default(), Counts::default());
    for cell in &cells {
        totals.add(&cell.counts);
        if days == 1 || cell.bucket + 1 == days {
            today.add(&cell.counts);
        }
    }
    let by_model: Vec<Value> = models
        .iter()
        .take(OVERVIEW_MODELS)
        .map(Group::row_with_trend)
        .collect();
    let by_purpose: Vec<Value> = purposes.iter().map(Group::row).collect();
    Ok(Json(json!({
        "days": days, "start": span.start, "step": span.step(), "timezone": "UTC",
        "totals": totals, "byModel": by_model, "byPurpose": by_purpose,
        "splits": {"model": split_groups(&models, &all), "purpose": split_groups(&purposes, &all)},
        "perBucket": per_bucket(&cells, span),
        "hours": hours, "today": today, "limits": limits,
    })))
}
/// One person's requests by day of the week (1 is Monday) and hour of the day in `zone`, a
/// time zone Postgres knows. Hours without requests are left out.
async fn hours_of_week(
    pool: &PgPool,
    owner: Uuid,
    start: DateTime<Utc>,
    zone: &str,
) -> Result<Vec<(i32, i32, i64)>, ApiError> {
    Ok(sqlx::query_as("SELECT EXTRACT(ISODOW FROM g.created_at AT TIME ZONE $3::text)::int,EXTRACT(HOUR FROM g.created_at AT TIME ZONE $3::text)::int,COUNT(*) FROM generation_usage g WHERE g.user_id=$1 AND g.created_at >= $2 GROUP BY 1,2 ORDER BY 1,2").bind(owner).bind(start).bind(zone).fetch_all(pool).await?)
}
#[derive(Deserialize)]
struct UserQuery {
    q: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}
#[derive(FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageUser {
    id: Uuid,
    username: String,
    display_name: String,
    role: Role,
    enabled: bool,
}
#[derive(FromRow)]
struct UserCounts {
    user_id: Uuid,
    today: bool,
    #[sqlx(flatten)]
    counts: Counts,
}
async fn admin_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<UserQuery>,
) -> Result<Json<Value>, ApiError> {
    state.auth.require_admin(&headers, false).await?;
    let search = query.q.unwrap_or_default();
    if search.len() > 256
        || query
            .limit
            .is_some_and(|limit| !(1..=1000).contains(&limit))
    {
        return Err(ApiError::bad("Invalid usage search or limit"));
    }
    let page = PageQuery {
        offset: query.offset,
        limit: query.limit,
    }
    .page(100);
    let users=sqlx::query_as::<_,UsageUser>("SELECT id,username,display_name,role,enabled FROM users WHERE $1='' OR strpos(lower(username),lower($1))>0 OR strpos(lower(display_name),lower($1))>0 OR id::text=$1 ORDER BY username,id LIMIT $2 OFFSET $3").bind(search.trim()).bind(page.fetch()).bind(page.offset).fetch_all(&state.store.pool).await?;
    let (users, has_more) = page.cut(users);
    // Batch all selected accounts instead of issuing several queries per user.
    let ids: Vec<Uuid> = users.iter().map(|user| user.id).collect();
    let aggregate_sql = format!("SELECT user_id,created_at >= (date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC') AS today,{AGGREGATES} FROM generation_usage g WHERE user_id=ANY($1) AND created_at >= (date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '29 days' GROUP BY user_id,today");
    let (aggregates, overrides, defaults) = tokio::try_join!(
        sqlx::query_as::<_, UserCounts>(sqlx::AssertSqlSafe(aggregate_sql.as_str()))
            .bind(&ids)
            .fetch_all(&state.store.pool),
        sqlx::query_as::<_, (Uuid, Value)>(
            "SELECT user_id,limits FROM user_limit_overrides WHERE user_id=ANY($1)"
        )
        .bind(&ids)
        .fetch_all(&state.store.pool),
        sqlx::query_scalar::<_, Value>("SELECT limits FROM site_limits WHERE id=TRUE")
            .fetch_one(&state.store.pool)
    )?;
    let mut by_user: HashMap<Uuid, (Counts, Counts)> = HashMap::new();
    for aggregate in aggregates {
        let (today, totals) = by_user.entry(aggregate.user_id).or_default();
        totals.add(&aggregate.counts);
        if aggregate.today {
            *today = aggregate.counts;
        }
    }
    let overrides: HashMap<Uuid, Value> = overrides.into_iter().collect();
    let users: Vec<Value> = users
        .into_iter()
        .map(|user| {
            let (today, totals) = by_user.remove(&user.id).unwrap_or_default();
            let limits = resolved(
                defaults.clone(),
                overrides
                    .get(&user.id)
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            )?;
            let mut value = json!(user);
            value["today"] = json!(today);
            value["totals"] = json!(totals);
            value["limits"] = json!(limits);
            Ok(value)
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(
        json!({"users":users,"hasMore":has_more,"periodDays":30,"timezone":"UTC","quotaBasis":QUOTA_BASIS}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverviewQuery {
    days: Option<i32>,
    group: Option<Uuid>,
    model: Option<String>,
    q: Option<String>,
}
impl OverviewQuery {
    /// The days, the model and the search, trimmed and checked.
    fn read(&self) -> Result<(i32, Option<String>, String), ApiError> {
        let days = self.days.unwrap_or(28);
        let trimmed = |text: &Option<String>| text.as_deref().unwrap_or_default().trim().to_owned();
        let (model, search) = (trimmed(&self.model), trimmed(&self.q));
        if !PERIODS.contains(&days) || search.len() > 256 || model.len() > 256 {
            return Err(ApiError::bad(
                "Choose 1, 7, 28 or 90 days, and a shorter model or search",
            ));
        }
        Ok((days, Some(model).filter(|m| !m.is_empty()), search))
    }
}
#[derive(Serialize, FromRow, Default)]
#[serde(rename_all = "camelCase")]
struct Totals {
    #[serde(flatten)]
    #[sqlx(flatten)]
    counts: Counts,
    people: i64,
}
#[derive(Serialize)]
struct Bucket {
    at: String,
    #[serde(flatten)]
    totals: Totals,
}
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
struct Heavy {
    id: Uuid,
    username: String,
    display_name: String,
    enabled: bool,
    last_active: DateTime<Utc>,
    #[serde(flatten)]
    #[sqlx(flatten)]
    counts: Counts,
}
impl Heavy {
    fn shown_name(&self) -> &str {
        if self.display_name.trim().is_empty() {
            &self.username
        } else {
            &self.display_name
        }
    }
}
/// Usage in a period ($1 start, $2 end or none), for a group ($3) and a model ($4).
const SCOPE: &str = "g.created_at >= $1 AND ($2::timestamptz IS NULL OR g.created_at < $2)
    AND ($3::uuid IS NULL OR g.user_id IN (SELECT user_id FROM user_group_members WHERE group_id=$3))
    AND ($4::text IS NULL OR g.model=$4)";
/// Binds a query's SCOPE. The caller adds what the query takes from $5 on.
fn scoped<'q, T>(
    sql: impl sqlx::SqlSafeStr,
    start: DateTime<Utc>,
    end: Option<DateTime<Utc>>,
    group: Option<Uuid>,
    model: Option<&'q str>,
) -> QueryAs<'q, Postgres, T, PgArguments>
where
    T: for<'r> FromRow<'r, PgRow>,
{
    sqlx::query_as(sql)
        .bind(start)
        .bind(end)
        .bind(group)
        .bind(model)
}
/// The administrators' overview being read on this replica: one at a time, since each
/// reads the whole period several times over.
static OVERVIEWS: Semaphore = Semaphore::const_new(1);
/// How long an overview waits for the one before it, and how long its statements may take
/// in all. Together less than the 30 seconds the page waits for an answer.
const OVERVIEW_WAIT: Duration = Duration::from_secs(8);
const OVERVIEW_TIME: Duration = Duration::from_secs(20);

/// A connection for some of an overview's statements, one after another, each stopped by
/// the database at the overview's deadline.
pub struct Lane {
    tx: Transaction<'static, Postgres>,
    until: Instant,
}
impl Lane {
    pub async fn open(pool: &PgPool, until: Instant) -> Result<Self, sqlx::Error> {
        let tx = pool.begin().await?;
        Ok(Self { tx, until })
    }
    /// The connection for one statement: the limit is what is left when this is called, so
    /// a second statement on the same answer could run past the deadline. Zero would mean
    /// no limit.
    pub async fn next(&mut self) -> Result<&mut PgConnection, sqlx::Error> {
        let left = self.until.saturating_duration_since(Instant::now());
        // Bound, not written into the statement: each new text would push another
        // statement out of the connection's cache of prepared ones.
        sqlx::query("SELECT set_config('statement_timeout',$1,true)")
            .bind(left.as_millis().max(1).to_string())
            .execute(&mut *self.tx)
            .await?;
        Ok(&mut self.tx)
    }
}
fn overview_error(error: sqlx::Error) -> ApiError {
    match error.as_database_error().and_then(|e| e.code()).as_deref() {
        Some("57014") => {
            ApiError::unavailable("Reading the usage took too long. Choose a shorter period.")
        }
        _ => error.into(),
    }
}
const PERIODS: [i32; 4] = [1, 7, 28, 90];
const OVERVIEW_PEOPLE: i64 = 100;
/// Share of a daily allowance from which someone counts as close to it.
const NEAR_LIMIT: f64 = 0.8;
/// Usage for administrators over a period: totals against the period before, a day-by-day
/// (or, for today, hour-by-hour) series, models, what requests were for, the people who used
/// the most, who is near a daily limit, what failed, and, when insights are on, what the
/// tokens went to. One is read at a time on each replica, within `OVERVIEW_TIME`.
async fn admin_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<OverviewQuery>,
) -> Result<Json<Value>, ApiError> {
    state.auth.require_admin(&headers, false).await?;
    let (days, model, search) = query.read()?;
    let pool = &state.store.pool;
    let groups: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id,name FROM user_groups ORDER BY name")
            .fetch_all(pool)
            .await?;
    if query
        .group
        .is_some_and(|g| !groups.iter().any(|(id, _)| *id == g))
    {
        return Err(ApiError::not_found());
    }
    let asked = Overview {
        days,
        group: query.group,
        model,
        search,
        groups,
    };
    overview_in_turn(pool.clone(), asked, OVERVIEW_WAIT, OVERVIEW_TIME).await
}
/// What an administrator chose to see.
struct Overview {
    days: i32,
    group: Option<Uuid>,
    model: Option<String>,
    search: String,
    groups: Vec<(Uuid, String)>,
}
/// Reads an overview once the one before it is done, waiting `wait` for that.
async fn overview_in_turn(
    pool: PgPool,
    asked: Overview,
    wait: Duration,
    time: Duration,
) -> Result<Json<Value>, ApiError> {
    let Ok(Ok(turn)) = tokio::time::timeout(wait, OVERVIEWS.acquire()).await else {
        return Err(ApiError::too_many(
            "Another usage overview is still being read. Try again in a moment.",
        ));
    };
    // Read to its end even when the page has gone: Postgres does not stop then, so the
    // next overview waits until these statements are over.
    tokio::spawn(async move {
        let _turn = turn;
        read_overview(&pool, asked, Instant::now() + time).await
    })
    .await
    .map_err(|_| ApiError::internal())?
}
async fn read_overview(
    pool: &PgPool,
    asked: Overview,
    until: Instant,
) -> Result<Json<Value>, ApiError> {
    let Overview {
        days,
        group,
        ref model,
        ref search,
        ref groups,
    } = asked;
    let model = model.as_deref();
    let span = Span::new(days, Utc::now());
    let start = span.start;
    let before = start - chrono::Duration::days(i64::from(days));
    let totals_sql = format!("SELECT {AGGREGATES},COUNT(DISTINCT g.user_id) AS people FROM generation_usage g WHERE {SCOPE}");
    let cells_sql = span.cells_sql(SCOPE);
    // Two connections share the statements, so the rest of the pool stays free.
    let (mut one, mut two) = tokio::try_join!(Lane::open(pool, until), Lane::open(pool, until))?;
    let ((cells, previous, choices), (counted, active, mut people, searched)) = tokio::try_join!(
        async {
            let cells = scoped::<Cell>(sqlx::AssertSqlSafe(cells_sql.as_str()), start, None, group, model)
                .fetch_all(one.next().await?)
                .await?;
            let previous = scoped::<Totals>(sqlx::AssertSqlSafe(totals_sql.as_str()), before, Some(start), group, model)
                .fetch_one(one.next().await?)
                .await?;
            let choices: Vec<String> = sqlx::query_scalar("SELECT DISTINCT model FROM generation_usage WHERE model IS NOT NULL AND created_at >= NOW()-INTERVAL '90 days' ORDER BY model")
                .fetch_all(one.next().await?)
                .await?;
            Ok((cells, previous, choices))
        },
        async {
            let counted = people_counts(two.next().await?, start, group, model).await?;
            let active = people_by_bucket(two.next().await?, span, group, model).await?;
            let most = OVERVIEW_PEOPLE + 1;
            let people = heaviest(two.next().await?, start, group, model, search, most).await?;
            // The search narrows the table of people, never the chart.
            let top = if search.is_empty() {
                None
            } else {
                let most = SPLIT_PARTS as i64;
                Some(heaviest(two.next().await?, start, group, model, "", most).await?)
            };
            Ok((counted, active, people, top))
        }
    )
    .map_err(overview_error)?;
    let has_more = people.len() > OVERVIEW_PEOPLE as usize;
    people.truncate(OVERVIEW_PEOPLE as usize);
    let top = searched.as_deref().unwrap_or(&people);
    let top = &top[..top.len().min(SPLIT_PARTS)];
    let ids: Vec<Uuid> = people.iter().chain(top).map(|p| p.id).collect();
    let (lines, (used_today, mix)) = tokio::try_join!(
        async { person_lines(one.next().await?, span, group, model, &ids).await },
        async {
            let today = used_today(two.next().await?, group).await?;
            let mix = crate::insights::usage_mix(&mut two, start, group, model).await?;
            Ok((today, mix))
        }
    )
    .map_err(overview_error)?;
    let allowances = Allowances::load(&mut one, used_today).await?;
    let (model_groups, purpose_groups) = (by_model_of(&cells, span), by_purpose_of(&cells, span));
    let all = all_of(&cells, span);
    let series = series_of(&cells, &active, span);
    let mut totals = Totals {
        counts: Counts::default(),
        people: counted.all,
    };
    for cell in &cells {
        totals.counts.add(&cell.counts);
    }
    let line_of = |id: &Uuid| {
        lines
            .get(id)
            .cloned()
            .unwrap_or_else(|| Line::new(span.buckets()))
    };
    let person_split = split(
        top.iter()
            .map(|p| (Some(p.shown_name().to_owned()), line_of(&p.id)))
            .collect(),
        usize::try_from(totals.people).unwrap_or_default(),
        all.clone(),
    );
    let people_with = |group: &Group, purpose: bool| {
        let key = (purpose, group.name.clone());
        json!(counted.of.get(&key).copied().unwrap_or_default())
    };
    let by_model: Vec<Value> = model_groups
        .iter()
        .take(OVERVIEW_MODELS)
        .map(|g| {
            let mut row = g.row_with_trend();
            row["people"] = people_with(g, false);
            row
        })
        .collect();
    let by_purpose: Vec<Value> = purpose_groups
        .iter()
        .map(|g| {
            let mut row = g.row();
            row["people"] = people_with(g, true);
            row
        })
        .collect();
    let people: Vec<Value> = people
        .iter()
        .map(|person| {
            let mut value = json!(person);
            value["trend"] = json!(line_of(&person.id).tokens);
            value["today"] = allowances.today_of(&person.id);
            value["limits"] = json!(allowances.limits_of(&person.id)?);
            value["override"] = json!(allowances.overrides.contains_key(&person.id));
            Ok(value)
        })
        .collect::<Result<_, ApiError>>()?;
    let limited = allowances.limited(&mut one).await.map_err(overview_error)?;
    Ok(Json(json!({
        "days": days, "group": group, "model": model, "timezone": "UTC", "quotaBasis": QUOTA_BASIS,
        "start": start, "step": span.step(), "groups": groups.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "models": choices, "totals": totals, "previous": previous, "series": series, "byModel": by_model,
        "byPurpose": by_purpose, "people": people, "hasMore": has_more,
        "splits": {"model": split_groups(&model_groups, &all), "purpose": split_groups(&purpose_groups, &all), "person": person_split},
        "perBucket": per_bucket(&cells, span),
        "problems": problems(&cells, &model_groups),
        "limits": resolved(allowances.defaults.clone(), json!({}))?, "overrides": allowances.overrides.len(),
        "atLimit": allowances.at_limit.len(), "nearLimit": allowances.near_limit.len(), "limited": limited, "mix": mix,
    })))
}
/// How many people used Chat in a period.
struct PeopleCounts {
    all: i64,
    /// By model, and by purpose (true).
    of: HashMap<(bool, Option<String>), i64>,
}
/// Counted from the distinct combinations, which is far quicker than distinct people over
/// every request.
async fn people_counts(
    db: &mut PgConnection,
    start: DateTime<Utc>,
    group: Option<Uuid>,
    model: Option<&str>,
) -> Result<PeopleCounts, sqlx::Error> {
    let sql = format!("WITH used AS (SELECT g.model,g.purpose,g.user_id FROM generation_usage g WHERE {SCOPE} GROUP BY 1,2,3) SELECT FALSE,model,COUNT(DISTINCT user_id) FROM used GROUP BY model UNION ALL SELECT TRUE,purpose,COUNT(DISTINCT user_id) FROM used GROUP BY purpose UNION ALL SELECT NULL,NULL,COUNT(DISTINCT user_id) FROM used");
    let rows = scoped::<(Option<bool>, Option<String>, i64)>(
        sqlx::AssertSqlSafe(sql.as_str()),
        start,
        None,
        group,
        model,
    )
    .fetch_all(db)
    .await?;
    let mut out = PeopleCounts {
        all: 0,
        of: HashMap::new(),
    };
    for (purpose, name, people) in rows {
        match purpose {
            Some(purpose) => {
                out.of.insert((purpose, name), people);
            }
            None => out.all = people,
        }
    }
    Ok(out)
}
/// How many people used Chat in each bucket that has requests.
async fn people_by_bucket(
    db: &mut PgConnection,
    span: Span,
    group: Option<Uuid>,
    model: Option<&str>,
) -> Result<HashMap<i32, i64>, sqlx::Error> {
    let sql = format!("SELECT bucket,COUNT(*) FROM (SELECT {} AS bucket,g.user_id FROM generation_usage g WHERE {SCOPE} GROUP BY 1,2) used GROUP BY bucket", span.bucket_sql());
    let rows = scoped::<(i32, i64)>(
        sqlx::AssertSqlSafe(sql.as_str()),
        span.start,
        None,
        group,
        model,
    )
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}
/// Every bucket with requests, oldest first.
fn series_of(cells: &[Cell], people: &HashMap<i32, i64>, span: Span) -> Vec<Bucket> {
    let mut by_bucket: BTreeMap<i32, Counts> = BTreeMap::new();
    for cell in cells {
        by_bucket.entry(cell.bucket).or_default().add(&cell.counts);
    }
    by_bucket
        .into_iter()
        .map(|(bucket, counts)| Bucket {
            at: span.name(bucket),
            totals: Totals {
                counts,
                people: people.get(&bucket).copied().unwrap_or_default(),
            },
        })
        .collect()
}
/// The people in scope who used the most tokens, most first, narrowed to a search.
async fn heaviest(
    db: &mut PgConnection,
    start: DateTime<Utc>,
    group: Option<Uuid>,
    model: Option<&str>,
    search: &str,
    limit: i64,
) -> Result<Vec<Heavy>, sqlx::Error> {
    let sql = format!("SELECT u.id,u.username,u.display_name,u.enabled,MAX(g.created_at) AS last_active,{AGGREGATES} FROM generation_usage g JOIN users u ON u.id=g.user_id WHERE {SCOPE} AND ($5='' OR strpos(lower(u.username),lower($5))>0 OR strpos(lower(u.display_name),lower($5))>0) GROUP BY u.id ORDER BY COALESCE(SUM(g.total_tokens),0) DESC,COUNT(*) DESC,u.username LIMIT $6");
    scoped::<Heavy>(sqlx::AssertSqlSafe(sql.as_str()), start, None, group, model)
        .bind(search)
        .bind(limit)
        .fetch_all(db)
        .await
}
#[derive(FromRow)]
struct PersonCell {
    user_id: Uuid,
    bucket: i32,
    #[sqlx(flatten)]
    counts: Counts,
}
/// What each of these people used, bucket by bucket. Only the people on the page are read,
/// however many others used Chat.
async fn person_lines(
    db: &mut PgConnection,
    span: Span,
    group: Option<Uuid>,
    model: Option<&str>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Line>, sqlx::Error> {
    let sql = format!("SELECT g.user_id,{} AS bucket,{AGGREGATES} FROM generation_usage g WHERE {SCOPE} AND g.user_id=ANY($5) GROUP BY 1,2", span.bucket_sql());
    let cells = scoped::<PersonCell>(
        sqlx::AssertSqlSafe(sql.as_str()),
        span.start,
        None,
        group,
        model,
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    let mut lines: HashMap<Uuid, Line> = HashMap::new();
    for cell in cells {
        lines
            .entry(cell.user_id)
            .or_insert_with(|| Line::new(span.buckets()))
            .add(cell.bucket, &cell.counts);
    }
    Ok(lines)
}
/// One model failing at one purpose.
#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Problem {
    model: Option<String>,
    purpose: String,
    errors: i64,
    /// All the model's requests in the period, for any purpose.
    requests: i64,
    last_at: Option<DateTime<Utc>>,
}
const OVERVIEW_PROBLEMS: usize = 5;
/// The models and purposes with the most failures in the period, most first.
fn problems(cells: &[Cell], models: &[Group]) -> Vec<Problem> {
    let mut failed: HashMap<(Option<&str>, &str), Problem> = HashMap::new();
    for cell in cells.iter().filter(|cell| cell.counts.errors > 0) {
        let problem = failed
            .entry((cell.model.as_deref(), &cell.purpose))
            .or_insert_with(|| Problem {
                model: cell.model.clone(),
                purpose: cell.purpose.clone(),
                errors: 0,
                requests: models
                    .iter()
                    .find(|g| g.name == cell.model)
                    .map_or(0, |g| g.counts.requests),
                last_at: None,
            });
        problem.errors += cell.counts.errors;
        problem.last_at = problem.last_at.max(cell.last_error);
    }
    let mut out: Vec<Problem> = failed.into_values().collect();
    out.sort_by(|a, b| {
        (b.errors, b.last_at, &a.model, &a.purpose)
            .cmp(&(a.errors, a.last_at, &b.model, &b.purpose))
    });
    out.truncate(OVERVIEW_PROBLEMS);
    out
}
/// Today's use against each person's own daily allowance, for everyone in the group who
/// used Chat today, whatever the model filter.
struct Allowances {
    defaults: Value,
    overrides: HashMap<Uuid, Value>,
    today: HashMap<Uuid, Value>,
    at_limit: Vec<Uuid>,
    near_limit: Vec<Uuid>,
}
/// Requests, tokens and reserved tokens of everyone in the group who used Chat today.
/// Tokens as admission counts them: reported, or estimated when a provider did not say.
async fn used_today(
    db: &mut PgConnection,
    group: Option<Uuid>,
) -> Result<Vec<(Uuid, i64, i64, i64)>, sqlx::Error> {
    let sql = format!("SELECT t.user_id,t.requests,t.charged,t.reserved_tokens FROM (SELECT g.user_id,COALESCE(SUM(COALESCE(g.charged_tokens,g.total_tokens)),0)::bigint AS charged,{AGGREGATES} FROM generation_usage g WHERE {SCOPE} GROUP BY g.user_id) t");
    let today = Span::new(1, Utc::now()).start;
    scoped(sqlx::AssertSqlSafe(sql.as_str()), today, None, group, None)
        .fetch_all(db)
        .await
}
impl Allowances {
    async fn load(
        lane: &mut Lane,
        used_today: Vec<(Uuid, i64, i64, i64)>,
    ) -> Result<Self, ApiError> {
        let (overrides, defaults) = Self::saved(lane).await.map_err(overview_error)?;
        let mut all = Self {
            defaults,
            overrides: overrides.into_iter().collect(),
            today: HashMap::new(),
            at_limit: Vec::new(),
            near_limit: Vec::new(),
        };
        for (id, requests, tokens, reserved) in used_today {
            let limits = all.limits_of(&id)?;
            let fraction = [
                limits.daily_requests.map(|l| requests as f64 / l as f64),
                limits
                    .daily_tokens
                    .map(|l| (tokens + reserved) as f64 / l as f64),
            ]
            .into_iter()
            .flatten()
            .fold(0.0, f64::max);
            if fraction >= 1.0 {
                all.at_limit.push(id);
            } else if fraction >= NEAR_LIMIT {
                all.near_limit.push(id);
            }
            all.today.insert(id, json!({"requests": requests, "totalTokens": tokens, "reservedTokens": reserved, "fraction": fraction}));
        }
        Ok(all)
    }
    /// Everyone's own limits, and the default ones.
    async fn saved(lane: &mut Lane) -> Result<(Vec<(Uuid, Value)>, Value), sqlx::Error> {
        let overrides = sqlx::query_as("SELECT user_id,limits FROM user_limit_overrides")
            .fetch_all(lane.next().await?)
            .await?;
        let defaults = sqlx::query_scalar("SELECT limits FROM site_limits WHERE id=TRUE")
            .fetch_one(lane.next().await?)
            .await?;
        Ok((overrides, defaults))
    }
    fn limits_of(&self, id: &Uuid) -> Result<Limits, ApiError> {
        resolved(
            self.defaults.clone(),
            self.overrides.get(id).cloned().unwrap_or_else(|| json!({})),
        )
    }
    fn today_of(&self, id: &Uuid) -> Value {
        self.today.get(id).cloned().unwrap_or_else(
            || json!({"requests": 0, "totalTokens": 0, "reservedTokens": 0, "fraction": 0.0}),
        )
    }
    /// The people at or near a daily limit, by name.
    async fn limited(&self, lane: &mut Lane) -> Result<Vec<Value>, sqlx::Error> {
        let named: Vec<(Uuid, String, String)> = sqlx::query_as("SELECT id,username,display_name FROM users WHERE id=ANY($1) ORDER BY display_name,username")
            .bind(self.at_limit.iter().chain(&self.near_limit).copied().collect::<Vec<_>>())
            .fetch_all(lane.next().await?)
            .await?;
        Ok(named
            .into_iter()
            .map(|(id, username, display_name)| json!({"id": id, "username": username, "displayName": display_name, "atLimit": self.at_limit.contains(&id), "today": self.today.get(&id)}))
            .collect())
    }
}
async fn limit_document(pool: &PgPool) -> Result<Value, ApiError> {
    let defaults: Value = sqlx::query_scalar("SELECT limits FROM site_limits WHERE id=TRUE")
        .fetch_one(pool)
        .await?;
    let overrides: Vec<(Uuid, Value)> =
        sqlx::query_as("SELECT user_id,limits FROM user_limit_overrides ORDER BY user_id")
            .fetch_all(pool)
            .await?;
    Ok(
        json!({"limits":resolved(defaults,json!({}))?,"overrides":overrides.into_iter().map(|(id,limits)|json!({"userId":id,"limits":limits})).collect::<Vec<_>>(),"timezone":"UTC","quotaBasis":QUOTA_BASIS}),
    )
}
async fn get_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    state.auth.require_admin(&headers, false).await?;
    Ok(Json(limit_document(&state.store.pool).await?))
}
pub(crate) async fn admin_transaction(
    pool: &PgPool,
    admin: Uuid,
) -> Result<Transaction<'_, Postgres>, ApiError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(7346281951102)")
        .execute(&mut *tx)
        .await?;
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND enabled AND role='admin' AND NOT password_change_required)",
    )
    .bind(admin)
    .fetch_one(&mut *tx)
    .await?;
    if !valid {
        return Err(ApiError::forbidden());
    }
    Ok(tx)
}
async fn audit(
    tx: &mut Transaction<'_, Postgres>,
    admin: Uuid,
    target: Option<Uuid>,
    limits: Value,
) -> Result<(), ApiError> {
    let target = target.map_or_else(Target::site, Target::user);
    audit::record(
        &mut **tx,
        Some(admin),
        Action::LIMITS_UPDATE,
        target,
        limits,
    )
    .await?;
    Ok(())
}
async fn save_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require_admin(&headers, true).await?;
    validate_patch(&body)?;
    let mut tx = admin_transaction(&state.store.pool, user.id).await?;
    let mut defaults: Value =
        sqlx::query_scalar("SELECT limits FROM site_limits WHERE id=TRUE FOR UPDATE")
            .fetch_one(&mut *tx)
            .await?;
    merge(&mut defaults, &body);
    sqlx::query("UPDATE site_limits SET limits=$1,updated_at=NOW() WHERE id=TRUE")
        .bind(&defaults)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, user.id, None, defaults).await?;
    tx.commit().await?;
    Ok(Json(limit_document(&state.store.pool).await?))
}
async fn save_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let user = state.auth.require_admin(&headers, true).await?;
    validate_patch(&body)?;
    let mut tx = admin_transaction(&state.store.pool, user.id).await?;
    if sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found());
    }
    sqlx::query("INSERT INTO user_limit_overrides(user_id,limits)VALUES($1,$2)ON CONFLICT(user_id)DO UPDATE SET limits=EXCLUDED.limits,updated_at=NOW()").bind(id).bind(&body).execute(&mut *tx).await?;
    audit(&mut tx, user.id, Some(id), body).await?;
    tx.commit().await?;
    Ok(Json(limit_document(&state.store.pool).await?))
}
async fn delete_override(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = state.auth.require_admin(&headers, true).await?;
    let mut tx = admin_transaction(&state.store.pool, user.id).await?;
    if sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Err(ApiError::not_found());
    }
    sqlx::query("DELETE FROM user_limit_overrides WHERE user_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    audit(&mut tx, user.id, Some(id), json!({"inherit":true})).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn health(
    State(state): State<AppState>,
    extensions: Extensions,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    state.auth.require_admin(&headers, false).await?;
    let client = state.auth.client_report(&extensions, &headers);
    let db = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(&state.store.pool),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    // The newest migration the database has, and the newest this build knows: during a
    // rollout an older replica can find the database ahead of it.
    let migration: Option<(i64, String)> = sqlx::query_as(
        "SELECT version, description FROM _sqlx_migrations WHERE success ORDER BY version DESC LIMIT 1",
    )
    .fetch_optional(&state.store.pool)
    .await
    .ok()
    .flatten();
    let about = json!({"version":env!("CARGO_PKG_VERSION"),"repository":env!("CARGO_PKG_REPOSITORY"),"migration":migration.map(|(version, description)| json!({"version":version,"description":description})),"buildMigration":crate::MIGRATOR.iter().map(|m| m.version).max(),"replica":std::env::var("HOSTNAME").ok(),"startedAt":*STARTED,"images":{"workspace":state.sandboxes.as_ref().map(|sb| sb.config().image.clone()),"browser":state.browsers.as_ref().map(|b| b.config().image.clone())}});
    Ok(Json(
        json!({"application":"obleth-chat","version":env!("CARGO_PKG_VERSION"),"about":about,"database":{"ready":db,"poolSize":state.store.pool.size(),"idleConnections":state.store.pool.num_idle()},"gateway":{"configured":state.gateway.is_some()},"oidc":{"configured":state.auth.oidc_enabled()},"client":client,"streams":{"activeOnReplica":state.metrics.streams.get(),"availableOnReplica":state.slots.available_permits()},"workspaces":{"enabled":state.sandboxes.is_some(),"namespace":state.sandboxes.as_ref().map(|sb| sb.config().namespace.clone()),"browser":state.browsers.is_some(),"off":state.workspaces_off},"shuttingDown":state.shutdown.is_cancelled(),"metricsPath":"/metrics","readinessPath":"/readyz","scope":"Current application replica; gateway readiness is checked when discovering models."}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hour: u32) -> DateTime<Utc> {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 20)
            .unwrap()
            .and_hms_opt(hour, 30, 0)
            .unwrap()
            .and_utc()
    }
    /// One cell: tokens for one request, failed when `error` is set.
    fn cell(bucket: i32, model: Option<&str>, purpose: &str, tokens: i64, error: bool) -> Cell {
        Cell {
            bucket,
            model: model.map(str::to_owned),
            purpose: purpose.into(),
            last_error: error.then(|| at(bucket as u32)),
            counts: Counts {
                requests: 1,
                total_tokens: tokens,
                errors: i64::from(error),
                ..Counts::default()
            },
        }
    }

    /// A slow overview ends at its deadline with something to do about it, holds two
    /// connections and no more, and lets no other one start, even once nobody waits for it.
    #[tokio::test]
    async fn an_overview_ends_in_time_and_the_next_one_waits_for_it() {
        let Some(db) = crate::test_support::Database::new().await else {
            return;
        };
        let read = |wait: u64, time: u64| {
            let asked = Overview {
                days: 90,
                group: None,
                model: None,
                search: String::new(),
                groups: Vec::new(),
            };
            let (wait, time) = (Duration::from_millis(wait), Duration::from_millis(time));
            tokio::spawn(overview_in_turn(db.pool.clone(), asked, wait, time))
        };
        let waiting = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pg_locks WHERE NOT granted AND relation='generation_usage'::regclass")
                .fetch_one(&db.pool)
                .await
                .unwrap()
        };
        assert!(read(5000, 5000).await.unwrap().is_ok());

        let mut lock = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE generation_usage IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        let slow = read(5000, 3000);
        for _ in 0..40 {
            if waiting().await == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(waiting().await, 2);
        slow.abort();
        let busy = read(300, 3000).await.unwrap().unwrap_err();
        assert_eq!(busy.0, StatusCode::TOO_MANY_REQUESTS);
        assert!(busy.1.contains("still being read"), "{}", busy.1);

        let late = read(6000, 300).await.unwrap().unwrap_err();
        assert_eq!(late.0, StatusCode::SERVICE_UNAVAILABLE);
        assert!(late.1.contains("Choose a shorter period"), "{}", late.1);
        lock.rollback().await.unwrap();
        assert!(read(5000, 5000).await.unwrap().is_ok());
        db.close().await;
    }

    /// Each statement gets only the time still left, so a view made of many slow ones ends
    /// at its deadline too.
    #[tokio::test]
    async fn every_statement_of_an_overview_has_only_the_time_left() {
        let Some(db) = crate::test_support::Database::new().await else {
            return;
        };
        sqlx::query("UPDATE insights SET enabled=TRUE,model='m'")
            .execute(&db.pool)
            .await
            .unwrap();
        let mut lock = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE conversation_labels IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        let time = Duration::from_secs(20);
        let mut lane = Lane::open(&db.pool, Instant::now() + time).await.unwrap();
        let (mix, _) = tokio::join!(
            crate::insights::usage_mix(&mut lane, Utc::now(), None, None),
            async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                lock.rollback().await.unwrap();
            }
        );
        assert_eq!(mix.unwrap()["enabled"], true);
        // What the last of its statements was given, after the first had waited two seconds.
        let given: i32 = sqlx::query_scalar(
            "SELECT setting::int FROM pg_settings WHERE name='statement_timeout'",
        )
        .fetch_one(&mut *lane.tx)
        .await
        .unwrap();
        assert!((1..=18_000).contains(&given), "{given}");

        // The small reads at the end say what to do as well when no time is left.
        let mut lock = db.pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE user_limit_overrides IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .unwrap();
        let mut late = Lane::open(&db.pool, Instant::now()).await.unwrap();
        let refused = Allowances::load(&mut late, Vec::new()).await.err().unwrap();
        assert_eq!(refused.0, StatusCode::SERVICE_UNAVAILABLE);
        lock.rollback().await.unwrap();
        drop((lane, late));
        db.close().await;
    }

    #[test]
    fn a_span_starts_at_midnight_and_counts_its_buckets() {
        let day = Span::new(1, at(13));
        assert_eq!((day.step(), day.buckets()), ("hour", 24));
        assert_eq!(day.name(7), "2026-11-20T07");
        assert_eq!(day.start.to_rfc3339(), "2026-11-20T00:00:00+00:00");
        let month = Span::new(30, at(13));
        assert_eq!((month.step(), month.buckets()), ("day", 30));
        assert_eq!(month.name(12), "2026-11-03");
        assert_eq!(month.start.to_rfc3339(), "2026-10-22T00:00:00+00:00");
    }

    #[test]
    fn a_split_names_five_and_folds_the_rest() {
        let span = Span::new(7, at(13));
        let mut cells: Vec<Cell> = ["a", "b", "c", "d"]
            .iter()
            .enumerate()
            .map(|(i, m)| cell(i as i32, Some(m), "chat", 100 - i as i64, false))
            .collect();
        // Records without a model are one of the five here, and no folded rest.
        cells.push(cell(6, None, "chat", 1000, false));
        let models = by_model_of(&cells, span);
        let five = split_groups(&models, &all_of(&cells, span));
        assert_eq!(five.len(), 5);
        assert_eq!((five[0].name.as_deref(), five[0].other), (None, None));
        assert_eq!(five[0].line.tokens, [0, 0, 0, 0, 0, 0, 1000]);

        cells.push(cell(2, Some("e"), "chat", 7, true));
        cells.push(cell(3, Some("f"), "chat", 5, false));
        let models = by_model_of(&cells, span);
        let all = all_of(&cells, span);
        let six = split_groups(&models, &all);
        assert_eq!(six.len(), 6);
        assert_eq!((six[5].name.as_deref(), six[5].other), (None, Some(2)));
        assert_eq!(six[5].line.tokens, [0, 0, 7, 5, 0, 0, 0]);
        assert_eq!(six[5].line.errors, [0, 0, 1, 0, 0, 0, 0]);
        for bucket in 0..7 {
            let sum: i64 = six.iter().map(|part| part.line.tokens[bucket]).sum();
            assert_eq!(sum, all.tokens[bucket], "the parts add up to the whole");
        }
        assert!(split_groups(&[], &Line::new(7)).is_empty());
    }

    #[test]
    fn the_folded_rest_is_never_negative() {
        let line = |n: i64| Line {
            tokens: vec![n],
            requests: vec![n],
            errors: vec![n],
        };
        // A person's request arrived after the period was added up.
        let out = split(vec![(Some("Ann".into()), line(9))], 3, line(4));
        assert_eq!(out[1].other, Some(2));
        assert_eq!(out[1].line, line(0));
    }

    #[test]
    fn groups_order_by_tokens_then_requests_then_name() {
        let span = Span::new(1, at(13));
        let cells = [
            cell(0, None, "chat", 5, false),
            cell(0, Some("b"), "chat", 5, false),
            cell(0, Some("a"), "chat", 5, false),
            cell(1, Some("z"), "chat", 2, false),
            cell(2, Some("z"), "chat", 3, false),
        ];
        let names: Vec<_> = by_model_of(&cells, span)
            .into_iter()
            .map(|g| g.name)
            .collect();
        assert_eq!(
            names,
            [Some("z".into()), Some("a".into()), Some("b".into()), None]
        );
    }

    #[test]
    fn problems_count_failures_against_all_the_models_requests() {
        let span = Span::new(1, at(13));
        let mut cells = vec![
            cell(1, Some("a"), "follow_up", 0, true),
            cell(4, Some("a"), "follow_up", 0, true),
            cell(5, Some("a"), "chat", 10, false),
            cell(6, Some("b"), "chat", 0, true),
            cell(7, None, "chat", 0, true),
        ];
        let found = problems(&cells, &by_model_of(&cells, span));
        assert_eq!(found.len(), 3);
        assert_eq!(
            found[0],
            Problem {
                model: Some("a".into()),
                purpose: "follow_up".into(),
                errors: 2,
                requests: 3,
                last_at: Some(at(4)),
            }
        );
        // Then the latest.
        assert_eq!(found[1].model, None);
        for name in ["c", "d", "e", "f"] {
            cells.push(cell(2, Some(name), "chat", 0, true));
        }
        assert_eq!(problems(&cells, &by_model_of(&cells, span)).len(), 5);
    }
}
