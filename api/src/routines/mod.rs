//! Routines: a prompt Chat runs for one person on a schedule, as that person, while
//! they are away. "Every weekday at 8:00, check my Slurm queue and tell me if a job
//! failed." Each run is an ordinary chat turn that Chat starts in a new chat, with
//! what the routine chose to turn on (a project, connections, a workspace, the
//! browser, knowledge), charged to the person in the usage ledger as any turn is.
//! Routines are always one person's, also in a shared project.
//!
//! A routine keeps notes between runs that its runs read and replace with the
//! routine_notes tool, and may be set to tell the person only when there is
//! something to report: its runs then have nothing_to_report, and a run that calls
//! it is kept in the routine's history but stays out of the chat list. Tools that
//! ask can be allowed for the routine; what destroys or replaces still asks. The
//! sidebar counts runs the person has not opened that reported or need them.
//!
//! Limits keep routines of people who stopped using Chat from running on: every
//! routine has an end date (30 days by default, renewable), a person's routines
//! pause after `idle_days` without using Chat, three failed runs in a row pause one,
//! each run has a time limit, a person has `per_person` routines at most, and a
//! turned-off account's never run. An administrator turns routines on (off as
//! installed) and sets the numbers. run.rs runs them; tools.rs is what a run adds
//! to its turn; schedule.rs says when they run.
//!
//! A routine of kind `board` is a board's pickup (pickup.rs): its runs work the cards
//! of one project's board, one at a time, that the person hands over or that its
//! scheduled slots take from Up next. It has every limit above.

pub mod pickup;
pub mod run;
pub mod schedule;
pub mod tools;

use crate::audit::{self, Action, Target};
use crate::paging::PageQuery;
use crate::{auth::Identity, error::ApiError, AppState};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use schedule::{Kind, Schedule};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{postgres::PgRow, PgPool, Row};
use uuid::Uuid;

pub use run::Running;

/// A new or renewed routine ends this many days on, or at the longest allowed.
pub const DEFAULT_DAYS: i32 = 30;
/// A run's time limit unless the person picks another.
pub const DEFAULT_MINUTES: i32 = 10;
/// The page offers Renew from this many days before the end.
pub const RENEW_DAYS: i32 = 3;
pub const NAME_CHARS: usize = 120;
pub const PROMPT_CHARS: usize = 8_000;
pub const NOTES_CHARS: usize = 8_000;
/// Failed runs in a row that pause a routine.
pub const FAILURES_TO_PAUSE: i32 = 3;
/// Runs kept in a routine's history; older ones go (their chats stay).
pub const KEEP_RUNS: i64 = 200;
const RUNS_SHOWN: i64 = 30;

// ---------------------------------------------------------------------------------
// Settings.

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Settings {
    pub enabled: bool,
    pub min_hours: i32,
    pub max_days: i32,
    pub idle_days: i32,
    pub per_person: i32,
    pub max_minutes: i32,
    pub at_once: i32,
}

impl Settings {
    /// Days a new or renewed routine runs for.
    pub fn default_days(&self) -> i32 {
        DEFAULT_DAYS.min(self.max_days)
    }

    pub fn default_minutes(&self) -> i32 {
        DEFAULT_MINUTES.min(self.max_minutes)
    }
}

pub async fn settings(pool: &PgPool) -> Result<Settings, sqlx::Error> {
    sqlx::query_as(
        "SELECT enabled, min_hours, max_days, idle_days, per_person, max_minutes, at_once FROM routine_settings WHERE id",
    )
    .fetch_one(pool)
    .await
}

/// Whether routines run on this server.
pub async fn available(s: &AppState) -> bool {
    s.gateway.is_some() && settings(&s.store.pool).await.is_ok_and(|r| r.enabled)
}

fn off() -> ApiError {
    ApiError::feature_off("Routines are turned off on this server")
}

/// Notes that the person used Chat: opened it or sent a message. Written at most
/// once an hour; routines pause for someone who has not used Chat for a while.
pub async fn touch(pool: &PgPool, user: Uuid) {
    let _ = sqlx::query(
        "UPDATE users SET last_active_at = NOW() WHERE id = $1
           AND (last_active_at IS NULL OR last_active_at < NOW() - INTERVAL '1 hour')",
    )
    .bind(user)
    .execute(pool)
    .await;
}

// ---------------------------------------------------------------------------------
// A routine.

const COLUMNS: &str = "r.id, r.name, r.prompt, r.model, r.project_id, r.collection_ids, r.connections_off,
    r.workspace, r.browser, r.schedule, r.at_time, r.weekday, r.every_hours, r.time_zone, r.quiet, r.minutes,
    r.notes, r.notes_at, r.status, r.paused_reason, r.ends_at, r.next_run_at, r.last_run_at, r.failures, r.created_at,
    r.kind, r.cards_per_slot,
    (r.ends_at AT TIME ZONE r.time_zone - INTERVAL '1 microsecond')::date AS ends_on";

#[derive(Clone, Debug)]
pub struct Routine {
    pub id: Uuid,
    pub name: String,
    pub prompt: String,
    pub model: String,
    pub project: Option<Uuid>,
    pub collections: Vec<Uuid>,
    pub connections_off: Vec<Uuid>,
    pub workspace: bool,
    pub browser: bool,
    pub schedule: Schedule,
    pub zone: String,
    pub quiet: bool,
    pub minutes: i32,
    pub notes: String,
    pub notes_at: Option<DateTime<Utc>>,
    pub status: String,
    pub paused_reason: Option<String>,
    pub ends_at: DateTime<Utc>,
    /// The last day it runs, in its zone.
    pub ends_on: NaiveDate,
    pub next_run_at: Option<DateTime<Utc>>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub failures: i32,
    pub created_at: DateTime<Utc>,
    /// prompt, or board for a board's pickup.
    pub kind: String,
    pub cards_per_slot: i32,
}

impl Routine {
    pub fn schedule_of(row: &PgRow) -> Schedule {
        Schedule {
            kind: Kind::parse(row.get("schedule")).unwrap_or(Kind::Daily),
            at: row.get("at_time"),
            weekday: row.get::<Option<i32>, _>("weekday").map(|d| d as u32),
            every: row.get::<Option<i32>, _>("every_hours").map(|h| h as u32),
        }
    }

    fn from_row(row: &PgRow) -> Self {
        Self {
            id: row.get("id"),
            name: row.get("name"),
            prompt: row.get("prompt"),
            model: row.get("model"),
            project: row.get("project_id"),
            collections: row.get("collection_ids"),
            connections_off: row.get("connections_off"),
            workspace: row.get("workspace"),
            browser: row.get("browser"),
            schedule: Self::schedule_of(row),
            zone: row.get("time_zone"),
            quiet: row.get("quiet"),
            minutes: row.get("minutes"),
            notes: row.get("notes"),
            notes_at: row.get("notes_at"),
            status: row.get("status"),
            paused_reason: row.get("paused_reason"),
            ends_at: row.get("ends_at"),
            ends_on: row.get("ends_on"),
            next_run_at: row.get("next_run_at"),
            last_run_at: row.get("last_run_at"),
            failures: row.get("failures"),
            created_at: row.get("created_at"),
            kind: row.get("kind"),
            cards_per_slot: row.get("cards_per_slot"),
        }
    }

    /// The routine as the page reads it.
    pub fn json(&self) -> Value {
        let s = &self.schedule;
        json!({
            "id": self.id,
            "name": self.name,
            "prompt": self.prompt,
            "model": self.model,
            "projectId": self.project,
            "collectionIds": self.collections,
            "connectionsOff": self.connections_off,
            "workspace": self.workspace,
            "browser": self.browser,
            "schedule": {
                "kind": s.kind.name(),
                "time": s.at.format("%H:%M").to_string(),
                "weekday": s.weekday,
                "everyHours": s.every,
            },
            "timeZone": self.zone,
            "quiet": self.quiet,
            "minutes": self.minutes,
            "notes": self.notes,
            "notesAt": self.notes_at,
            "status": self.status,
            "pausedReason": self.paused_reason,
            "endsAt": self.ends_at,
            "endsOn": self.ends_on,
            "nextRunAt": self.next_run_at,
            // The slot it runs at, without its spread: what "at about 8:00" names.
            "nextSlotAt": self.next_run_at.map(|at| at - schedule::spread(self.id)),
            "lastRunAt": self.last_run_at,
            "failures": self.failures,
            "createdAt": self.created_at,
            "kind": self.kind,
            "cardsPerSlot": self.cards_per_slot,
        })
    }
}

/// The person's routine, or Not found.
pub async fn one(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Routine, ApiError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM routines r WHERE r.id = $1 AND r.owner_id = $2"
    )))
    .bind(id)
    .bind(owner)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)?;
    Ok(Routine::from_row(&row))
}

/// The person's routines, oldest first, each with its project (while they may open
/// it), its last run and whether a run is going.
pub async fn list_for(pool: &PgPool, owner: Uuid) -> Result<Vec<Value>, sqlx::Error> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS}, p.name AS project_name, p.color AS project_color,
                l.status AS last_status, l.summary AS last_summary, l.started_at AS last_started,
                l.conversation_id AS last_chat,
                EXISTS (SELECT 1 FROM routine_runs g WHERE g.routine_id = r.id AND g.status = 'running') AS running
         FROM routines r
         LEFT JOIN projects p ON p.id = r.project_id AND {}
         LEFT JOIN LATERAL (SELECT status, summary, started_at, conversation_id FROM routine_runs x
                            WHERE x.routine_id = r.id AND x.status <> 'running'
                            ORDER BY x.started_at DESC LIMIT 1) l ON TRUE
         WHERE r.owner_id = $1 ORDER BY r.created_at, r.id",
        crate::projects::VISIBLE
    )))
    .bind(owner)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(listed).collect())
}

fn listed(row: &PgRow) -> Value {
    let mut item = Routine::from_row(row).json();
    item["project"] = match row.get::<Option<String>, _>("project_name") {
        Some(name) => json!({"id": row.get::<Option<Uuid>, _>("project_id"), "name": name,
            "color": row.get::<Option<String>, _>("project_color")}),
        None => Value::Null,
    };
    item["lastRun"] = match row.get::<Option<String>, _>("last_status") {
        Some(status) => {
            json!({"status": status, "summary": row.get::<Option<String>, _>("last_summary"),
            "startedAt": row.get::<Option<DateTime<Utc>>, _>("last_started"),
            "conversationId": row.get::<Option<Uuid>, _>("last_chat")})
        }
        None => Value::Null,
    };
    item["running"] = json!(row.get::<bool, _>("running"));
    item
}

// ---------------------------------------------------------------------------------
// What a person saves.

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ScheduleInput {
    pub kind: String,
    pub time: String,
    pub weekday: Option<u32>,
    pub every_hours: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RoutineInput {
    pub name: String,
    pub prompt: String,
    pub model: Option<String>,
    pub project_id: Option<Uuid>,
    #[serde(default)]
    pub collection_ids: Vec<Uuid>,
    #[serde(default)]
    pub connections_off: Vec<Uuid>,
    #[serde(default)]
    pub workspace: bool,
    #[serde(default)]
    pub browser: bool,
    pub schedule: ScheduleInput,
    pub time_zone: String,
    #[serde(default)]
    pub quiet: bool,
    pub minutes: Option<i32>,
    /// The last day it runs, in its zone; 30 days on by default.
    pub ends_on: Option<NaiveDate>,
}

/// A routine as checked: what is stored.
#[derive(Debug)]
pub struct Checked {
    pub name: String,
    pub prompt: String,
    pub model: String,
    pub project: Option<Uuid>,
    pub collections: Vec<Uuid>,
    pub connections_off: Vec<Uuid>,
    pub workspace: bool,
    pub browser: bool,
    pub schedule: Schedule,
    pub zone: String,
    pub quiet: bool,
    pub minutes: i32,
    pub ends_at: DateTime<Utc>,
    /// A board's pickup, and how many cards of Up next each slot takes.
    pub board: bool,
    pub cards_per_slot: i32,
}

/// The parts of a routine checked without the database.
pub fn check_text(
    input: &RoutineInput,
    settings: &Settings,
) -> Result<(String, String, Schedule, i32), ApiError> {
    check_text_for(input, settings, false)
}

/// As `check_text`, for a board's pickup when `board`: its prompt, the standing
/// instructions for the board's cards, may be empty.
pub fn check_text_for(
    input: &RoutineInput,
    settings: &Settings,
    board: bool,
) -> Result<(String, String, Schedule, i32), ApiError> {
    let name = tools::one_line(&input.name, usize::MAX);
    if name.is_empty() || name.chars().count() > NAME_CHARS {
        return Err(ApiError::bad(
            "Give the routine a name of 1 to 120 characters",
        ));
    }
    let prompt = input.prompt.trim().to_owned();
    if board && prompt.chars().count() > PROMPT_CHARS {
        return Err(ApiError::bad(
            "Standing instructions are up to 8,000 characters",
        ));
    }
    if !board && (prompt.is_empty() || prompt.chars().count() > PROMPT_CHARS) {
        return Err(ApiError::bad("Say what to do in 1 to 8,000 characters"));
    }
    let kind = Kind::parse(&input.schedule.kind)
        .ok_or_else(|| ApiError::bad("Choose daily, weekdays, weekly or every few hours"))?;
    let at = NaiveTime::parse_from_str(input.schedule.time.trim(), "%H:%M")
        .map_err(|_| ApiError::bad("Give the time as HH:MM"))?;
    let schedule = Schedule {
        kind,
        at,
        weekday: input.schedule.weekday.filter(|_| kind == Kind::Weekly),
        every: input.schedule.every_hours.filter(|_| kind == Kind::Hours),
    };
    schedule
        .check(settings.min_hours as u32)
        .map_err(ApiError::bad)?;
    let minutes = input.minutes.unwrap_or(settings.default_minutes());
    if !(1..=settings.max_minutes).contains(&minutes) {
        return Err(ApiError::bad(format!(
            "A run's time limit is 1 to {} minutes",
            settings.max_minutes
        )));
    }
    Ok((name, prompt, schedule, minutes))
}

/// Checks what a person saves: their own model, project, collections and
/// connections, a zone Postgres knows, and an end date within the longest allowed.
pub async fn check(
    s: &AppState,
    user: &Identity,
    input: &RoutineInput,
    settings: &Settings,
) -> Result<Checked, ApiError> {
    check_for(s, user, input, settings, false).await
}

/// As `check`, for a board's pickup when `board`.
pub async fn check_for(
    s: &AppState,
    user: &Identity,
    input: &RoutineInput,
    settings: &Settings,
    board: bool,
) -> Result<Checked, ApiError> {
    let pool = &s.store.pool;
    let (name, prompt, schedule, minutes) = check_text_for(input, settings, board)?;
    let zone = crate::project_log::find_zone(pool, input.time_zone.trim())
        .await?
        .ok_or_else(|| ApiError::bad("That is not a time zone this server knows"))?;
    let gateway = s.gateway.as_ref().ok_or_else(off)?;
    let model = match input
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
    {
        Some(model) => model.to_owned(),
        None => {
            crate::models::preferences(pool, user.id)
                .await
                .default_model
        }
    };
    let choices = crate::models::choices(pool, gateway, user).await?;
    if !choices.iter().any(|m| m.id == model) {
        return Err(ApiError::bad("Choose a model you may use"));
    }
    if let Some(project) = input.project_id {
        let visible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id = $2 AND {})",
            crate::projects::VISIBLE
        )))
        .bind(user.id)
        .bind(project)
        .fetch_one(pool)
        .await?;
        if !visible {
            return Err(ApiError::bad("Choose one of your projects"));
        }
    }
    if input.collection_ids.len() > 8 {
        return Err(ApiError::bad("A routine can search up to 8 collections"));
    }
    let collections: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT c.id FROM knowledge_collections c WHERE c.id = ANY($2) AND {} ORDER BY c.name",
        crate::knowledge::VISIBLE
    )))
    .bind(user.id)
    .bind(&input.collection_ids)
    .fetch_all(pool)
    .await?;
    let connections_off: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM connections WHERE id = ANY($2) AND (owner_id = $1 OR owner_id IS NULL) ORDER BY id LIMIT 200",
    )
    .bind(user.id)
    .bind(&input.connections_off)
    .fetch_all(pool)
    .await?;
    if input.workspace && !s.sandboxes.as_ref().is_some_and(|sb| sb.allowed(user)) {
        return Err(ApiError::bad(
            "Workspaces are not available to your account",
        ));
    }
    if input.browser && !s.browsers.as_ref().is_some_and(|b| b.allowed(user)) {
        return Err(ApiError::bad(
            "The browser is not available to your account",
        ));
    }
    let today = today(pool, &zone).await?;
    let ends_on = input
        .ends_on
        .unwrap_or(today + Duration::days(settings.default_days().into()));
    if ends_on < today || (ends_on - today).num_days() > i64::from(settings.max_days) {
        return Err(ApiError::bad(format!(
            "Choose an end date from today to {} days on",
            settings.max_days
        )));
    }
    Ok(Checked {
        name,
        prompt,
        model,
        project: input.project_id,
        collections,
        connections_off,
        workspace: input.workspace,
        browser: input.browser,
        ends_at: end_of(pool, ends_on, &zone).await?,
        schedule,
        zone,
        quiet: input.quiet && !board,
        minutes,
        board,
        cards_per_slot: 1,
    })
}

async fn today(pool: &PgPool, zone: &str) -> Result<NaiveDate, sqlx::Error> {
    sqlx::query_scalar("SELECT (NOW() AT TIME ZONE $1)::date")
        .bind(zone)
        .fetch_one(pool)
        .await
}

/// When a day ends in a zone: the routine runs through its last day.
async fn end_of(pool: &PgPool, day: NaiveDate, zone: &str) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar("SELECT ($1::date + 1)::timestamp AT TIME ZONE $2")
        .bind(day)
        .bind(zone)
        .fetch_one(pool)
        .await
}

/// Makes a routine, on, with its first run at its next slot.
pub async fn create(
    pool: &PgPool,
    owner: Uuid,
    c: &Checked,
    settings: &Settings,
) -> Result<Uuid, ApiError> {
    let id = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    // One at a time per person, so two quick saves cannot pass the count together.
    crate::store::lock_owner(
        &mut tx,
        owner,
        crate::store::Require::EnabledNoPasswordChange,
    )
    .await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routines WHERE owner_id = $1")
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
    if count >= i64::from(settings.per_person) {
        return Err(ApiError::conflict(format!(
            "You have {} routines, the most you may have. Delete one to make another.",
            settings.per_person
        )));
    }
    let next = schedule::next_run(&mut *tx, &c.schedule, &c.zone, id, Utc::now()).await?;
    sqlx::query(
        "INSERT INTO routines (id, owner_id, name, prompt, model, project_id, collection_ids, connections_off,
           workspace, browser, schedule, at_time, weekday, every_hours, time_zone, quiet, minutes, ends_at, next_run_at,
           kind, cards_per_slot)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)",
    )
    .bind(id)
    .bind(owner)
    .bind(&c.name)
    .bind(&c.prompt)
    .bind(&c.model)
    .bind(c.project)
    .bind(&c.collections)
    .bind(&c.connections_off)
    .bind(c.workspace)
    .bind(c.browser)
    .bind(c.schedule.kind.name())
    .bind(c.schedule.at)
    .bind(c.schedule.weekday.map(|d| d as i32))
    .bind(c.schedule.every.map(|h| h as i32))
    .bind(&c.zone)
    .bind(c.quiet)
    .bind(c.minutes)
    .bind(c.ends_at)
    .bind(next)
    .bind(if c.board { "board" } else { "prompt" })
    .bind(c.cards_per_slot)
    .execute(&mut *tx)
    .await
    .map_err(|e| match &e {
        sqlx::Error::Database(d) if d.constraint() == Some("routines_owner_id_board_idx") => {
            ApiError::conflict("You already pick up this board's cards")
        }
        _ => e.into(),
    })?;
    tx.commit().await?;
    Ok(id)
}

/// Saves a routine's settings. Its next run moves to its next slot; an ended one
/// given a new end date runs again.
pub async fn update(pool: &PgPool, owner: Uuid, id: Uuid, c: &Checked) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    let next = schedule::next_run(&mut *tx, &c.schedule, &c.zone, id, Utc::now()).await?;
    let done = sqlx::query(
        "UPDATE routines SET name = $3, prompt = $4, model = $5, project_id = $6, collection_ids = $7,
           connections_off = $8, workspace = $9, browser = $10, schedule = $11, at_time = $12, weekday = $13,
           every_hours = $14, time_zone = $15, quiet = $16, minutes = $17, ends_at = $18, cards_per_slot = $20,
           status = CASE WHEN status = 'ended' AND $18 > NOW() THEN 'on' ELSE status END,
           next_run_at = CASE WHEN status = 'paused' THEN next_run_at WHEN $18 > NOW() THEN $19 END,
           updated_at = NOW()
         WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .bind(&c.name)
    .bind(&c.prompt)
    .bind(&c.model)
    .bind(c.project)
    .bind(&c.collections)
    .bind(&c.connections_off)
    .bind(c.workspace)
    .bind(c.browser)
    .bind(c.schedule.kind.name())
    .bind(c.schedule.at)
    .bind(c.schedule.weekday.map(|d| d as i32))
    .bind(c.schedule.every.map(|h| h as i32))
    .bind(&c.zone)
    .bind(c.quiet)
    .bind(c.minutes)
    .bind(c.ends_at)
    .bind(next)
    .bind(c.cards_per_slot)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    tx.commit().await?;
    Ok(())
}

/// Pauses a routine for the person, or resumes it from whatever paused it: its
/// failures start over and it runs at its next slot.
pub async fn set_paused(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    paused: bool,
) -> Result<(), ApiError> {
    let routine = one(pool, owner, id).await?;
    if routine.status == "ended" {
        return Err(ApiError::conflict(
            "This routine has ended. Renew it first.",
        ));
    }
    if paused {
        sqlx::query(
            "UPDATE routines SET status = 'paused', paused_reason = 'person', updated_at = NOW() WHERE id = $1 AND owner_id = $2",
        )
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await?;
        return Ok(());
    }
    let next = schedule::next_run(pool, &routine.schedule, &routine.zone, id, Utc::now()).await?;
    sqlx::query(
        "UPDATE routines SET status = 'on', paused_reason = NULL, failures = 0, next_run_at = $3, updated_at = NOW()
         WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .bind(next)
    .execute(pool)
    .await?;
    Ok(())
}

/// Moves the end date to the default days from today, never closer than it is; an
/// ended routine runs again. A routine keeps a schedule the server stopped offering
/// only to the end date it has: with one it is not renewed.
pub async fn renew(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    settings: &Settings,
) -> Result<(), ApiError> {
    let routine = one(pool, owner, id).await?;
    if routine.schedule.check(settings.min_hours as u32).is_err() {
        return Err(ApiError::bad(
            "This routine runs more often than this server now allows. Choose another schedule, then renew it.",
        ));
    }
    let today = today(pool, &routine.zone).await?;
    let ends_at = end_of(
        pool,
        today + Duration::days(settings.default_days().into()),
        &routine.zone,
    )
    .await?;
    let next = schedule::next_run(pool, &routine.schedule, &routine.zone, id, Utc::now()).await?;
    sqlx::query(
        "UPDATE routines SET ends_at = GREATEST(ends_at, $3),
           next_run_at = CASE WHEN status = 'ended' THEN $4 ELSE next_run_at END,
           status = CASE WHEN status = 'ended' THEN 'on' ELSE status END,
           failures = CASE WHEN status = 'ended' THEN 0 ELSE failures END,
           updated_at = NOW()
         WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .bind(ends_at)
    .bind(next)
    .execute(pool)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------
// Routes.

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/routines", get(list).post(make))
        .route("/api/routines/badge", get(badge))
        .route("/api/routines/opened", post(opened))
        .route("/api/routines/{id}", get(detail).put(edit).delete(remove))
        .route("/api/routines/{id}/runs", get(runs))
        .route("/api/routines/{id}/run", post(run_now))
        .route("/api/routines/{id}/pause", post(pause))
        .route("/api/routines/{id}/resume", post(resume))
        .route("/api/routines/{id}/renew", post(renew_route))
        .route("/api/routines/{id}/notes", axum::routing::put(save_notes))
        .route(
            "/api/routines/{id}/grants",
            post(add_grant).delete(remove_grant),
        )
        .route("/api/admin/routines", get(admin_read).put(admin_save))
        .with_state(state.clone())
        .merge(pickup::router(state))
}

/// The person, when routines run on this server.
pub(super) async fn person(
    s: &AppState,
    headers: &HeaderMap,
    mutation: bool,
) -> Result<(Identity, Settings), ApiError> {
    let user = s.auth.require(headers, mutation).await?;
    let settings = settings(&s.store.pool).await?;
    if !settings.enabled || s.gateway.is_none() {
        return Err(off());
    }
    Ok((user, settings))
}

/// What the page needs to offer: the limits that apply to the person.
pub(super) fn limits(settings: &Settings) -> Value {
    json!({
        "minHours": settings.min_hours,
        "maxDays": settings.max_days,
        "defaultDays": settings.default_days(),
        "maxMinutes": settings.max_minutes,
        "defaultMinutes": settings.default_minutes(),
        "perPerson": settings.per_person,
        "idleDays": settings.idle_days,
        "renewDays": RENEW_DAYS,
    })
}

async fn list(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let (user, settings) = person(&s, &headers, false).await?;
    Ok(Json(json!({
        "routines": list_for(&s.store.pool, user.id).await?,
        "limits": limits(&settings),
    })))
}

async fn make(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<RoutineInput>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (user, settings) = person(&s, &headers, true).await?;
    let checked = check(&s, &user, &body, &settings).await?;
    let id = create(&s.store.pool, user.id, &checked, &settings).await?;
    touch(&s.store.pool, user.id).await;
    let Json(body) = reply(&s, user.id, id).await?;
    Ok((StatusCode::CREATED, Json(body)))
}

/// The routine with its project, grants and newest runs.
pub(super) async fn reply(s: &AppState, owner: Uuid, id: Uuid) -> Result<Json<Value>, ApiError> {
    let pool = &s.store.pool;
    let routine = list_for(pool, owner)
        .await?
        .into_iter()
        .find(|r| r["id"] == json!(id))
        .ok_or_else(ApiError::not_found)?;
    let grants = sqlx::query(
        "SELECT g.connection_id, g.tool_name, g.created_at, c.name, c.tools FROM routine_grants g
         JOIN connections c ON c.id = g.connection_id WHERE g.routine_id = $1 ORDER BY c.name, g.tool_name",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let grants: Vec<Value> = grants
        .iter()
        .map(|g| {
            let tool: String = g.get("tool_name");
            let title = g
                .get::<Value, _>("tools")
                .as_array()
                .and_then(|list| list.iter().find(|t| t["name"] == json!(tool)).cloned())
                .and_then(|t| t["title"].as_str().map(str::to_owned));
            json!({"connectionId": g.get::<Uuid, _>("connection_id"), "connection": g.get::<String, _>("name"),
                "tool": tool, "title": title, "createdAt": g.get::<DateTime<Utc>, _>("created_at")})
        })
        .collect();
    let (runs, more) = run_page(pool, owner, id, PageQuery::default()).await?;
    Ok(Json(
        json!({"routine": routine, "grants": grants, "runs": runs, "more": more}),
    ))
}

/// A page of the routine's runs, newest first.
async fn run_page(
    pool: &PgPool,
    owner: Uuid,
    id: Uuid,
    page: PageQuery,
) -> Result<(Vec<Value>, bool), sqlx::Error> {
    let page = page.page(RUNS_SHOWN);
    let rows = sqlx::query(
        "SELECT x.id, x.status, x.summary, x.quiet_reason, x.waiting, x.by_hand, x.started_at, x.ended_at,
                x.seen_at IS NOT NULL AS seen, c.id AS chat, k.id AS card, k.title AS card_title
         FROM routine_runs x LEFT JOIN conversations c ON c.id = x.conversation_id AND c.owner_id = x.owner_id
         LEFT JOIN project_cards k ON k.id = x.card_id
         WHERE x.routine_id = $1 AND x.owner_id = $2 ORDER BY x.started_at DESC LIMIT $3 OFFSET $4",
    )
    .bind(id)
    .bind(owner)
    .bind(page.fetch())
    .bind(page.offset)
    .fetch_all(pool)
    .await?;
    let (rows, more) = page.cut(rows);
    Ok((
        rows.iter()
            .map(|r| {
                json!({"id": r.get::<Uuid, _>("id"), "status": r.get::<String, _>("status"),
                    "summary": r.get::<String, _>("summary"), "waiting": r.get::<Option<Value>, _>("waiting"),
                    "byHand": r.get::<bool, _>("by_hand"), "startedAt": r.get::<DateTime<Utc>, _>("started_at"),
                    "endedAt": r.get::<Option<DateTime<Utc>>, _>("ended_at"), "seen": r.get::<bool, _>("seen"),
                    "conversationId": r.get::<Option<Uuid>, _>("chat"),
                    "card": r.get::<Option<Uuid>, _>("card").map(|id| json!({"id": id, "title": r.get::<String, _>("card_title")}))})
            })
            .collect(),
        more,
    ))
}

async fn detail(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, settings) = person(&s, &headers, false).await?;
    let Json(mut body) = reply(&s, user.id, id).await?;
    body["limits"] = limits(&settings);
    Ok(Json(body))
}

async fn runs(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(page): Query<PageQuery>,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = person(&s, &headers, false).await?;
    one(&s.store.pool, user.id, id).await?;
    let (items, more) = run_page(&s.store.pool, user.id, id, page).await?;
    Ok(Json(json!({"items": items, "more": more})))
}

async fn edit(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<RoutineInput>,
) -> Result<Json<Value>, ApiError> {
    let (user, settings) = person(&s, &headers, true).await?;
    if one(&s.store.pool, user.id, id).await?.kind == "board" {
        return Err(ApiError::conflict("Change a board's pickup from its board"));
    }
    let checked = check(&s, &user, &body, &settings).await?;
    update(&s.store.pool, user.id, id, &checked).await?;
    touch(&s.store.pool, user.id).await;
    reply(&s, user.id, id).await
}

/// The runs whose chat goes with them when they leave the history: quiet runs whose
/// chat the person never opened. Every other run's chat is an ordinary chat.
pub(crate) const FORGOTTEN: &str =
    "status = 'quiet' AND seen_at IS NULL AND conversation_id IS NOT NULL";

/// Deletes the chats of quiet runs that left the history unopened, as Delete in the
/// chat list does. One the person took up meanwhile (restored, written in, running)
/// or that is already gone is left.
pub(crate) async fn forget_chats(store: &crate::store::Store, chats: &[(Uuid, Uuid)]) {
    for (owner, chat) in chats {
        match store.delete_quiet_run_chat(*owner, *chat).await {
            Ok(true) => {}
            Ok(false) => tracing::debug!(chat = %chat, "a quiet run's chat was taken up and kept"),
            Err(error) => {
                tracing::debug!(chat = %chat, error = %error.1, "a quiet run's chat was kept")
            }
        }
    }
}

/// Deletes the routine with its history and grants, and the chats of its quiet runs
/// the person never opened. The chats of its other runs stay.
async fn remove(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let mut tx = s.store.pool.begin().await?;
    let found: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM routines WHERE id = $1 AND owner_id = $2 FOR UPDATE")
            .bind(id)
            .bind(user.id)
            .fetch_optional(&mut *tx)
            .await?;
    if found.is_none() {
        return Err(ApiError::not_found());
    }
    let chats: Vec<(Uuid, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT owner_id, conversation_id FROM routine_runs WHERE routine_id = $1 AND {FORGOTTEN}"
    )))
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    // A card a run of the routine works now, or left in Needs you, is not left where
    // nothing goes on with it: its answer could no longer reach the routine.
    let working: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT x.card_id, x.conversation_id FROM routine_runs x
         JOIN project_cards c ON c.id = x.card_id AND c.chat_id = x.conversation_id
         WHERE x.routine_id = $1 AND (x.status = 'running' OR c.status = 'waiting')",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    // Cards waiting for a board's pickup stay where they are, with a line saying why
    // the assistant did not take them.
    sqlx::query("UPDATE project_cards SET progress = $2 WHERE queued_for = $1")
        .bind(id)
        .bind(pickup::TURNED_OFF_WAITING)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM routines WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    forget_chats(&s.store, &chats).await;
    for (card, chat) in working {
        pickup::turned_off(&s.store.pool, user.id, card, chat).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn run_now(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    touch(&s.store.pool, user.id).await;
    run::run_now(&s, user.id, id).await?;
    let Json(body) = reply(&s, user.id, id).await?;
    Ok((StatusCode::ACCEPTED, Json(body)))
}

async fn pause(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    set_paused(&s.store.pool, user.id, id, true).await?;
    reply(&s, user.id, id).await
}

async fn resume(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    // Resuming is using Chat, so an idle pause does not come straight back.
    sqlx::query("UPDATE users SET last_active_at = NOW() WHERE id = $1")
        .bind(user.id)
        .execute(&s.store.pool)
        .await?;
    set_paused(&s.store.pool, user.id, id, false).await?;
    // A board's pickup starts the cards that waited for it while it was paused.
    if one(&s.store.pool, user.id, id).await?.kind == "board" {
        pickup::start_queued(&s, id).await;
    }
    reply(&s, user.id, id).await
}

async fn renew_route(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let (user, settings) = person(&s, &headers, true).await?;
    touch(&s.store.pool, user.id).await;
    renew(&s.store.pool, user.id, id, &settings).await?;
    reply(&s, user.id, id).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotesInput {
    text: String,
}

/// Replaces the routine's notes, as the person writes them.
pub async fn set_notes(pool: &PgPool, owner: Uuid, id: Uuid, text: &str) -> Result<(), ApiError> {
    let text = text.trim();
    if text.chars().count() > NOTES_CHARS {
        return Err(ApiError::bad("Notes hold 8,000 characters at most"));
    }
    let done = sqlx::query(
        "UPDATE routines SET notes = $3, notes_at = NOW() WHERE id = $1 AND owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .bind(text)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(())
}

async fn save_notes(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<NotesInput>,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    set_notes(&s.store.pool, user.id, id, &body.text).await?;
    reply(&s, user.id, id).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GrantInput {
    connection_id: Uuid,
    tool: String,
}

/// "Allow for this routine" from the routine's page or a run's step that ended
/// waiting: the tool runs without asking in its runs, unless a call destroys or
/// replaces what exists.
async fn add_grant(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<GrantInput>,
) -> Result<Json<Value>, ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    let mut tx = s.store.pool.begin().await?;
    tools::grant_in(&mut tx, user.id, id, body.connection_id, body.tool.trim()).await?;
    tx.commit().await?;
    reply(&s, user.id, id).await
}

async fn remove_grant(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<GrantInput>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    one(&s.store.pool, user.id, id).await?;
    sqlx::query("DELETE FROM routine_grants WHERE routine_id = $1 AND connection_id = $2 AND tool_name = $3")
        .bind(id)
        .bind(body.connection_id)
        .bind(body.tool.trim())
        .execute(&s.store.pool)
        .await?;
    reply(&s, user.id, id).await
}

/// Runs the person has not opened that reported or need them: the sidebar's count.
pub async fn unseen(pool: &PgPool, owner: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM routine_runs WHERE owner_id = $1 AND seen_at IS NULL AND status IN ('reported', 'needs')",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
}

async fn badge(State(s): State<AppState>, headers: HeaderMap) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    let count = if available(&s).await {
        unseen(&s.store.pool, user.id).await?
    } else {
        0
    };
    Ok(Json(json!({"count": count})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Opened {
    conversation_id: Uuid,
}

/// The person opened a chat: a run of theirs in it is no longer new.
pub async fn mark_opened(pool: &PgPool, owner: Uuid, chat: Uuid) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE routine_runs SET seen_at = NOW() WHERE conversation_id = $1 AND owner_id = $2 AND seen_at IS NULL",
    )
    .bind(chat)
    .bind(owner)
    .execute(pool)
    .await?
    .rows_affected())
}

async fn opened(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Opened>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    mark_opened(&s.store.pool, user.id, body.conversation_id).await?;
    Ok(Json(
        json!({"count": unseen(&s.store.pool, user.id).await?}),
    ))
}

// ---------------------------------------------------------------------------------
// Administration.

async fn admin_json(s: &AppState, settings: &Settings) -> Result<Value, sqlx::Error> {
    let (routines, people, on): (i64, i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(DISTINCT owner_id), COUNT(*) FILTER (WHERE status = 'on') FROM routines",
    )
    .fetch_one(&s.store.pool)
    .await?;
    let week: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM routine_runs WHERE started_at > NOW() - INTERVAL '7 days'",
    )
    .fetch_one(&s.store.pool)
    .await?;
    Ok(json!({
        "enabled": settings.enabled,
        "minHours": settings.min_hours,
        "maxDays": settings.max_days,
        "idleDays": settings.idle_days,
        "perPerson": settings.per_person,
        "maxMinutes": settings.max_minutes,
        "atOnce": settings.at_once,
        "routines": routines,
        "people": people,
        "on": on,
        "runsThisWeek": week,
        "gateway": s.gateway.is_some(),
    }))
}

async fn admin_read(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    s.auth.require_admin(&headers, false).await?;
    let settings = settings(&s.store.pool).await?;
    Ok(Json(admin_json(&s, &settings).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AdminInput {
    pub enabled: bool,
    pub min_hours: i32,
    pub max_days: i32,
    pub idle_days: i32,
    pub per_person: i32,
    pub max_minutes: i32,
    pub at_once: i32,
}

impl AdminInput {
    fn check(&self) -> Result<(), ApiError> {
        let ranges = [
            (self.min_hours, 1, 24, "The shortest gap is 1 to 24 hours"),
            (self.max_days, 1, 365, "The longest run of days is 1 to 365"),
            (
                self.idle_days,
                1,
                365,
                "Pausing after 1 to 365 days without use",
            ),
            (
                self.per_person,
                1,
                100,
                "Each person may have 1 to 100 routines",
            ),
            (
                self.max_minutes,
                1,
                240,
                "A run's longest time limit is 1 to 240 minutes",
            ),
            (self.at_once, 1, 64, "Runs at once on each replica: 1 to 64"),
        ];
        for (value, low, high, message) in ranges {
            if !(low..=high).contains(&value) {
                return Err(ApiError::bad(message));
            }
        }
        Ok(())
    }
}

/// Writes the settings and the audit row that says who changed them.
pub async fn save_settings(
    pool: &PgPool,
    admin: Uuid,
    input: &AdminInput,
) -> Result<Settings, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let saved: Settings = sqlx::query_as(
        "UPDATE routine_settings SET enabled = $1, min_hours = $2, max_days = $3, idle_days = $4, per_person = $5,
           max_minutes = $6, at_once = $7, updated_at = NOW()
         WHERE id RETURNING enabled, min_hours, max_days, idle_days, per_person, max_minutes, at_once",
    )
    .bind(input.enabled)
    .bind(input.min_hours)
    .bind(input.max_days)
    .bind(input.idle_days)
    .bind(input.per_person)
    .bind(input.max_minutes)
    .bind(input.at_once)
    .fetch_one(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        Some(admin),
        Action::ROUTINES_UPDATE,
        Target::site(),
        json!({"enabled": saved.enabled, "minHours": saved.min_hours, "maxDays": saved.max_days,
            "idleDays": saved.idle_days, "perPerson": saved.per_person, "maxMinutes": saved.max_minutes,
            "atOnce": saved.at_once}),
    )
    .await?;
    tx.commit().await?;
    Ok(saved)
}

async fn admin_save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<AdminInput>,
) -> Result<Json<Value>, ApiError> {
    let admin = s.auth.require_admin(&headers, true).await?;
    body.check()?;
    if body.enabled && s.gateway.is_none() {
        return Err(ApiError::bad(
            "Routines ask models through the gateway; connect one first",
        ));
    }
    let saved = save_settings(&s.store.pool, admin.id, &body).await?;
    Ok(Json(admin_json(&s, &saved).await?))
}

#[cfg(test)]
mod tests;
