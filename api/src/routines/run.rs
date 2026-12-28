//! Running routines. Every minute the worker ends the routines whose end date has
//! passed, pauses those of people who have not used Chat for a while, and claims the
//! routines that are due. Claiming moves a routine's next run to its next slot after
//! now, so a routine that missed slots while Chat was down runs once, and locks its
//! row so that with several replicas one of them starts each run. Each replica runs
//! at most `at_once` runs; the rest wait for a later tick.
//!
//! A run is an ordinary chat turn that Chat starts in a new chat, as the person and
//! charged to them, with `Started::Routine`. The runner watches it, stops it at the
//! routine's time limit as Stop does, and records how it went: reported, nothing to
//! report (decided by the nothing_to_report call, never by the reply's text), needs
//! the person, failed, stopped at the time limit, or skipped when Chat cannot reach
//! the models for them until they sign in again.
//!
//! A board pickup's slot does not start a run itself: it puts the top cards of Up
//! next in the queue, and the tick then starts queued cards, one run at a time for
//! each board (pickup.rs).

use super::pickup;
use super::schedule;
use super::tools::{one_line, Run, RunCard};
use super::{settings, Routine, FAILURES_TO_PAUSE, KEEP_RUNS};
use crate::auth::grants::SIGN_IN_AGAIN;
use crate::background::identity_of;
use crate::error::{code, ApiError};
use crate::gateway::Gateway;
use crate::lifecycle::TurnEnd;
use crate::{launch_turn, lifecycle, models, AppState, Launch, Started};
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};
use sqlx::{PgPool, Row};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// How often the runner looks at a run it started.
const WATCH_EVERY: Duration = Duration::from_secs(2);
/// A run still marked running this long after its time limit lost its replica.
const ORPHAN_MINUTES: i32 = 10;

/// How a run went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Reported,
    Quiet,
    Needs,
    Failed,
    Stopped,
    Skipped,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Reported => "reported",
            Outcome::Quiet => "quiet",
            Outcome::Needs => "needs",
            Outcome::Failed => "failed",
            Outcome::Stopped => "stopped",
            Outcome::Skipped => "skipped",
        }
    }

    /// In words, as the next run's model reads it.
    pub fn words(name: &str) -> &'static str {
        match name {
            "reported" => "it reported",
            "quiet" => "it had nothing to report",
            "needs" => "it stopped for the person's say",
            "failed" => "it failed",
            "stopped" => "it stopped at its time limit",
            "skipped" => "it was skipped",
            _ => "it was still running",
        }
    }
}

/// How a run ended, as it is recorded.
#[derive(Clone, Debug, PartialEq)]
pub struct Ending {
    pub outcome: Outcome,
    pub summary: String,
    /// A failure that counts toward pausing the routine: not one Chat caused by
    /// restarting.
    pub counts: bool,
}

impl Ending {
    pub(super) fn new(outcome: Outcome, summary: impl Into<String>) -> Self {
        Self {
            outcome,
            summary: one_line(&summary.into(), 300),
            counts: outcome == Outcome::Failed,
        }
    }
}

/// What a run's chat says about how it went.
#[derive(Debug, Default)]
pub struct Seen<'a> {
    /// The reply's status and error.
    pub status: &'a str,
    pub error: Option<&'a str>,
    pub content: &'a str,
    /// The reply ends at questions for the person.
    pub asked: bool,
    /// The step the run was waiting at for the person's say, when it ended.
    pub waiting: Option<&'a Value>,
    /// nothing_to_report's reason, when the model called it.
    pub quiet: Option<&'a str>,
    /// The runner stopped the turn at the time limit.
    pub timed_out: bool,
    pub minutes: i32,
}

/// Decides how a run went from what its chat holds and what its tools recorded.
/// Being quiet comes from the nothing_to_report call, never from the reply's text.
pub fn ending(seen: &Seen) -> Ending {
    if seen.error.is_some_and(|e| e.starts_with(SIGN_IN_AGAIN)) {
        return Ending {
            counts: false,
            ..Ending::new(Outcome::Skipped, "You need to sign in")
        };
    }
    if let Some(step) = seen.waiting {
        let what = step["label"].as_str().unwrap_or("a tool");
        return Ending::new(Outcome::Needs, format!("Needs your say: {what}"));
    }
    if seen.asked {
        return Ending::new(Outcome::Needs, "Has a question for you");
    }
    if seen.timed_out {
        return Ending::new(
            Outcome::Stopped,
            format!("Stopped at the time limit ({} minutes)", seen.minutes),
        );
    }
    if seen.status != "completed" {
        if seen.error == Some(&TurnEnd::Stopped.message()) {
            return Ending {
                counts: false,
                ..Ending::new(Outcome::Stopped, "Stopped before it finished")
            };
        }
        if seen.error == Some(&TurnEnd::ShuttingDown.message()) {
            return Ending {
                counts: false,
                ..Ending::new(Outcome::Failed, "Chat restarted during the run")
            };
        }
        return Ending::new(
            Outcome::Failed,
            seen.error.unwrap_or("The run stopped before it finished"),
        );
    }
    if let Some(reason) = seen.quiet {
        return Ending::new(Outcome::Quiet, reason);
    }
    Ending::new(Outcome::Reported, first_line(seen.content))
}

/// The reply's first line of text, without Markdown's marks.
pub fn first_line(content: &str) -> String {
    let text = crate::store::strip_records(crate::background::after_thinking(content));
    let line = text
        .lines()
        .map(|l| {
            l.trim()
                .trim_start_matches(['#', '>', '-', '*', ' '])
                .trim()
        })
        .find(|l| !l.is_empty() && !l.starts_with("```"))
        .unwrap_or("")
        .replace("**", "");
    if line.is_empty() {
        "Finished".into()
    } else {
        one_line(&line, 200)
    }
}

// ---------------------------------------------------------------------------------
// Runs going on this replica.

/// How many runs this replica has going, so that it starts no more than `at_once`.
#[derive(Clone, Default)]
pub struct Running(Arc<AtomicUsize>);

/// One run's place; it is given back when dropped.
pub struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Running {
    pub fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    /// A place while fewer than `limit` runs go.
    pub fn try_take(&self, limit: usize) -> Option<Place> {
        let mut now = self.0.load(Ordering::SeqCst);
        while now < limit {
            match self
                .0
                .compare_exchange(now, now + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Some(Place(self.0.clone())),
                Err(seen) => now = seen,
            }
        }
        None
    }

    /// A place for a run already claimed.
    pub(super) fn take(&self) -> Place {
        self.0.fetch_add(1, Ordering::SeqCst);
        Place(self.0.clone())
    }
}

// ---------------------------------------------------------------------------------
// The worker.

pub async fn worker(s: AppState, shutdown: CancellationToken) {
    let pass = || async {
        if let Err(error) = tick(&s).await {
            tracing::warn!("routines: {error}");
        }
    };
    crate::worker::every(
        crate::worker::ROUTINES,
        crate::worker::Start::AfterPeriod,
        shutdown,
        pass,
    )
    .await
}

/// One pass: tidies up, then starts the runs that are due and fit. Returns the runs
/// it started.
pub async fn tick(s: &AppState) -> Result<Vec<Uuid>, sqlx::Error> {
    let Some(gateway) = s.gateway.clone() else {
        return Ok(vec![]);
    };
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    if !settings.enabled {
        return Ok(vec![]);
    }
    tidy(pool, settings.idle_days).await?;
    for run in orphans(pool).await? {
        if let Err(error) = settle(s, run, false).await {
            tracing::warn!(run = %run, "routines: could not settle a run its replica left: {error}");
        }
    }
    let room = (settings.at_once as usize).saturating_sub(s.routines.count());
    if room == 0 || s.shutdown.is_cancelled() {
        return Ok(vec![]);
    }
    let mut runs = claim(pool, room as i64).await?;
    // Claimed runs are committed: start them before anything else can fail.
    for run in &runs {
        start(s, gateway.clone(), *run, s.routines.take());
    }
    // Then the cards waiting for a board's pickup, in the room that is left. A card
    // not taken stays queued for the next pass.
    let left = room.saturating_sub(runs.len());
    if left > 0 {
        match pickup::claim_cards(pool, left as i64, settings.idle_days, None).await {
            Ok(cards) => {
                for run in &cards {
                    start(s, gateway.clone(), *run, s.routines.take());
                }
                runs.extend(cards);
            }
            Err(error) => tracing::warn!("routines: could not take board cards: {error}"),
        }
    }
    Ok(runs)
}

/// Ends routines past their end date and pauses those of people who have not used
/// Chat for `idle_days`.
pub async fn tidy(pool: &PgPool, idle_days: i32) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE routines SET status = 'ended', paused_reason = NULL, next_run_at = NULL, updated_at = NOW()
         WHERE status <> 'ended' AND ends_at <= NOW()",
    )
    .execute(pool)
    .await?;
    // A card does not wait for a pickup that has ended: it stays where it is, with a
    // line saying why the assistant did not take it.
    sqlx::query(
        "UPDATE project_cards SET queued_for = NULL, queued_at = NULL, queued_hand = FALSE, progress = $1
         WHERE queued_for IN (SELECT id FROM routines WHERE status = 'ended')",
    )
    .bind(pickup::ENDED_WAITING)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE routines r SET status = 'paused', paused_reason = 'idle', updated_at = NOW()
         FROM users u WHERE u.id = r.owner_id AND r.status = 'on'
           AND GREATEST(COALESCE(u.last_active_at, '-infinity'), COALESCE(u.last_sign_in_at, '-infinity'))
               < NOW() - make_interval(days => $1)",
    )
    .bind(idle_days)
    .execute(pool)
    .await?;
    Ok(())
}

/// Runs still marked running well after their time limit: their replica stopped.
async fn orphans(pool: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM routine_runs WHERE status = 'running'
           AND deadline_at < NOW() - make_interval(mins => $1) LIMIT 20",
    )
    .bind(ORPHAN_MINUTES)
    .fetch_all(pool)
    .await
}

/// Claims up to `limit` due routines: each moves to its next slot after now and gets
/// a run, unless one of its runs is still going (Run now), when the slot is passed
/// over. A board's pickup gets no run here: its slot queues cards of Up next, which
/// `pickup::claim_cards` starts. Rows another replica holds are skipped. Returns the
/// new runs.
pub async fn claim(pool: &PgPool, limit: i64) -> Result<Vec<Uuid>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let rows = sqlx::query(
        "SELECT r.id, r.owner_id, r.schedule, r.at_time, r.weekday, r.every_hours, r.time_zone, r.minutes,
                r.kind, r.project_id, r.cards_per_slot,
                EXISTS (SELECT 1 FROM routine_runs x WHERE x.routine_id = r.id AND x.status = 'running') AS going
         FROM routines r JOIN users u ON u.id = r.owner_id AND u.enabled
         WHERE r.status = 'on' AND r.next_run_at <= NOW() AND r.ends_at > NOW()
         ORDER BY r.next_run_at LIMIT $1
         FOR UPDATE OF r SKIP LOCKED",
    )
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&mut *tx)
        .await?;
    let mut runs = Vec::new();
    for row in rows {
        let id: Uuid = row.get("id");
        let schedule = Routine::schedule_of(&row);
        let zone: String = row.get("time_zone");
        let next = schedule::next_run(&mut *tx, &schedule, &zone, id, now).await?;
        sqlx::query("UPDATE routines SET next_run_at = $2, updated_at = NOW() WHERE id = $1")
            .bind(id)
            .bind(next)
            .execute(&mut *tx)
            .await?;
        if row.get::<String, _>("kind") == "board" {
            pickup::queue_slot(
                &mut tx,
                id,
                row.get("owner_id"),
                row.get("project_id"),
                row.get("cards_per_slot"),
            )
            .await?;
            continue;
        }
        if row.get::<bool, _>("going") {
            tracing::info!(routine = %id, "a routine's slot came while its run was still going");
            continue;
        }
        let run = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at)
             VALUES ($1, $2, $3, NOW() + make_interval(mins => $4))",
        )
        .bind(run)
        .bind(id)
        .bind(row.get::<Uuid, _>("owner_id"))
        .bind(row.get::<i32, _>("minutes"))
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE routines SET last_run_at = NOW() WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        runs.push(run);
    }
    tx.commit().await?;
    Ok(runs)
}

/// Starts a claimed run in the background, holding its place until it ends.
pub fn start(s: &AppState, gateway: Gateway, run: Uuid, place: Place) {
    let s = s.clone();
    tokio::spawn(async move {
        if let Err(error) = execute(&s, gateway, run).await {
            tracing::warn!(run = %run, "routines: {error}");
        }
        drop(place);
    });
}

// ---------------------------------------------------------------------------------
// One run.

/// A run as it starts: its routine's settings at that moment.
pub(super) struct Starting {
    pub(super) run: Run,
    pub(super) owner: Uuid,
    pub(super) prompt: String,
    pub(super) model: String,
    pub(super) project: Option<Uuid>,
    pub(super) collections: Vec<Uuid>,
    pub(super) connections_off: Vec<Uuid>,
    pub(super) workspace: bool,
    pub(super) browser: bool,
    /// A board pickup's run, whose card may be gone by now.
    pub(super) board: bool,
}

async fn load(pool: &PgPool, run: Uuid) -> Result<Option<Starting>, sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT x.id AS run, r.id, r.owner_id, r.name, r.prompt, r.model, r.project_id,
                r.collection_ids, r.connections_off, r.workspace, r.browser, r.quiet, r.time_zone,
                r.notes, r.kind, x.by_hand, x.card_id, k.title AS card_title,
                l.status AS last_status,
                to_char(l.started_at AT TIME ZONE r.time_zone, 'FMDay FMDD FMMonth YYYY \"at\" HH24:MI') AS last_local
         FROM routine_runs x JOIN routines r ON r.id = x.routine_id
         LEFT JOIN project_cards k ON k.id = x.card_id
         LEFT JOIN LATERAL (SELECT started_at, status FROM routine_runs p
                            WHERE p.routine_id = r.id AND p.id <> x.id AND p.status <> 'running'
                            ORDER BY p.started_at DESC LIMIT 1) l ON TRUE
         WHERE x.id = $1 AND x.status = 'running'",
    )
    .bind(run)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let last = row
        .get::<Option<String>, _>("last_local")
        .zip(row.get::<Option<String>, _>("last_status"))
        .map(|(when, status)| format!("on {when} ({})", Outcome::words(&status)));
    Ok(Some(Starting {
        run: Run {
            id: run,
            routine: row.get("id"),
            name: row.get("name"),
            notes: row.get("notes"),
            last,
            quiet: row.get("quiet"),
            zone: row.get("time_zone"),
            card: row
                .get::<Option<Uuid>, _>("card_id")
                .zip(row.get::<Option<String>, _>("card_title"))
                .map(|(id, title)| RunCard {
                    id,
                    title,
                    handed: row.get("by_hand"),
                    instructions: row.get("prompt"),
                }),
            workspace: row.get("workspace"),
        },
        owner: row.get("owner_id"),
        prompt: row.get("prompt"),
        model: row.get("model"),
        project: row.get("project_id"),
        collections: row.get("collection_ids"),
        connections_off: row.get("connections_off"),
        workspace: row.get("workspace"),
        browser: row.get("browser"),
        board: row.get::<String, _>("kind") == "board",
    }))
}

/// Why a run did not start, and whether to pause its routine for it.
pub(super) struct NotStarted {
    pub(super) ending: Ending,
    pub(super) pause: Option<&'static str>,
}

impl From<Ending> for NotStarted {
    fn from(ending: Ending) -> Self {
        Self {
            ending,
            pause: None,
        }
    }
}

impl From<sqlx::Error> for NotStarted {
    fn from(error: sqlx::Error) -> Self {
        tracing::warn!("routines: a run could not start: {error}");
        Ending::new(Outcome::Failed, "The run could not start just now").into()
    }
}

/// Runs a claimed run to its end and records how it went.
pub async fn execute(s: &AppState, gateway: Gateway, run: Uuid) -> Result<(), sqlx::Error> {
    let pool = &s.store.pool;
    let Some(starting) = load(pool, run).await? else {
        return Ok(());
    };
    let begun = if starting.run.card.is_some() {
        pickup::begin(s, gateway, &starting).await
    } else if starting.board {
        // Its card was deleted after the claim: there is nothing to work.
        Err(Ending {
            counts: false,
            ..Ending::new(
                Outcome::Skipped,
                "The card was deleted before the run started",
            )
        }
        .into())
    } else {
        begin(s, gateway, &starting).await
    };
    match begun {
        Ok((chat, generation)) => {
            let timed_out = watch(s, starting.owner, chat, generation, run).await;
            settle(s, run, timed_out).await
        }
        Err(not) => {
            if starting.run.card.is_some() {
                pickup::not_started(pool, run, &not.ending).await;
            }
            end(s, run, &not.ending, not.pause).await
        }
    }
}

/// Makes the run's chat as a new chat with the routine's choices, and starts its
/// turn. Returns the chat and the turn's generation.
async fn begin(s: &AppState, gateway: Gateway, st: &Starting) -> Result<(Uuid, Uuid), NotStarted> {
    let pool = &s.store.pool;
    let Some(user) = identity_of(pool, st.owner).await? else {
        return Err(Ending {
            counts: false,
            ..Ending::new(Outcome::Skipped, "The account is turned off")
        }
        .into());
    };
    if let Some(project) = st.project {
        let visible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id = $2 AND {})",
            crate::projects::VISIBLE
        )))
        .bind(st.owner)
        .bind(project)
        .fetch_one(pool)
        .await?;
        if !visible {
            return Err(NotStarted {
                ending: Ending::new(
                    Outcome::Failed,
                    "You can no longer open the routine's project",
                ),
                pause: Some("project"),
            });
        }
    }
    let preferences = models::preferences(pool, st.owner).await;
    let today: NaiveDate = sqlx::query_scalar("SELECT (NOW() AT TIME ZONE $1)::date")
        .bind(&st.run.zone)
        .fetch_one(pool)
        .await?;
    let title = format!(
        "{} · {}",
        one_line(&st.run.name, 120),
        today.format("%-d %b %Y")
    );
    let chat = s
        .store
        .create_with_effort(st.owner, &title, &st.model, preferences.reasoning_effort)
        .await
        .map_err(|e| Ending::new(Outcome::Failed, e.1))?
        .id;
    sqlx::query("UPDATE routine_runs SET conversation_id = $2 WHERE id = $1")
        .bind(st.run.id)
        .bind(chat)
        .execute(pool)
        .await?;
    let started = async {
        prepare(s, &user, chat, st).await?;
        let overrides = models::ParameterOverrides {
            system_prompt: Some(preferences.system_prompt.clone()).filter(|t| !t.is_empty()),
            temperature: Some(preferences.temperature),
            top_p: Some(preferences.top_p),
            max_tokens: Some(preferences.max_tokens).filter(|t| *t > 0),
            reasoning_effort: Some(preferences.reasoning_effort),
        };
        let launch = Launch {
            content: st.prompt.clone(),
            model: st.model.clone(),
            attachment_ids: vec![],
            overrides,
            variant: None,
        };
        // Nothing reads the live stream; the reply is saved as it is written.
        launch_turn(
            s.clone(),
            gateway,
            user.clone(),
            Started::Routine(st.run.clone()),
            chat,
            launch,
        )
        .await?;
        Ok::<(), ApiError>(())
    }
    .await;
    if let Err(error) = started {
        // A chat that never got its message is not left behind.
        let _ = sqlx::query(
            "DELETE FROM conversations c WHERE id = $1 AND owner_id = $2
             AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id)",
        )
        .bind(chat)
        .bind(st.owner)
        .execute(pool)
        .await;
        return Err(not_started(&error).into());
    }
    // Hidden from the chat list while it runs; shown once it has something to say.
    let generation: Option<Uuid> = sqlx::query_scalar(
        "UPDATE conversations SET archived = TRUE WHERE id = $1 RETURNING active_generation",
    )
    .bind(chat)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok((chat, generation.unwrap_or_default()))
}

/// A turn that could not start: skipped when the person must sign in again, their
/// own allowance is used up or Chat is full, failed otherwise.
pub(super) fn not_started(error: &ApiError) -> Ending {
    let skipped = |summary: String| Ending {
        counts: false,
        ..Ending::new(Outcome::Skipped, summary)
    };
    match error.code() {
        Some(code::SIGN_IN_AGAIN) => return skipped("You need to sign in".into()),
        Some(code::AT_ONCE) => {
            return skipped(
                "You had as many responses going as your account allows; it runs at the next time"
                    .into(),
            )
        }
        Some(code::DAILY_ALLOWANCE) => {
            // The message's first sentence says which allowance.
            let why = error
                .1
                .split(". ")
                .next()
                .unwrap_or("")
                .trim_end_matches('.');
            return skipped(format!("{why}; it runs at the next time"));
        }
        _ => {}
    }
    if error.0 == StatusCode::TOO_MANY_REQUESTS {
        return skipped("Chat was busy; it runs at the next time".into());
    }
    Ending::new(Outcome::Failed, error.1.clone())
}

/// Gives the run's chat what the routine chose, as a new chat gets from the
/// composer's choices: its project, collections, browser, the connections it does
/// not use, and a workspace, which starts with the project's code.
pub(super) async fn prepare(
    s: &AppState,
    user: &crate::auth::Identity,
    chat: Uuid,
    st: &Starting,
) -> Result<(), ApiError> {
    let pool = &s.store.pool;
    if let Some(project) = st.project {
        sqlx::query("UPDATE conversations SET project_id = $3 WHERE id = $1 AND owner_id = $2")
            .bind(chat)
            .bind(user.id)
            .bind(project)
            .execute(pool)
            .await?;
    }
    if !st.collections.is_empty() && s.knowledge.is_some() {
        crate::knowledge::set_for_conversation(pool, user, chat, &st.collections).await?;
    }
    if st.browser {
        if let Some(browsers) = s.browsers.as_ref().filter(|b| b.allowed(user)) {
            browsers.set_on(user.id, chat, true).await?;
        }
    }
    if !st.connections_off.is_empty() {
        sqlx::query(
            "INSERT INTO conversation_connections_off (conversation_id, connection_id)
             SELECT $1, id FROM connections WHERE id = ANY($3) AND (owner_id = $2 OR owner_id IS NULL)
             ON CONFLICT DO NOTHING",
        )
        .bind(chat)
        .bind(user.id)
        .bind(&st.connections_off)
        .execute(pool)
        .await?;
    }
    if st.workspace && s.sandboxes.as_ref().is_some_and(|sb| sb.allowed(user)) {
        crate::launch_workspace(s, user, chat)
            .await
            .map_err(ApiError::unavailable)?;
    }
    Ok(())
}

/// Narrows an earlier run's chat, which a run goes on in, to what the routine allows
/// now: the browser off when the routine has it off, the connections it does not
/// use off, and only collections it still searches. What the chat itself has off
/// stays off. The workspace follows the run itself (`Run::workspace`).
pub(super) async fn narrow(
    s: &AppState,
    user: &crate::auth::Identity,
    chat: Uuid,
    st: &Starting,
) -> Result<(), ApiError> {
    let pool = &s.store.pool;
    if !st.browser {
        sqlx::query("UPDATE conversations SET browser = FALSE WHERE id = $1 AND owner_id = $2")
            .bind(chat)
            .bind(user.id)
            .execute(pool)
            .await?;
    }
    sqlx::query(
        "DELETE FROM conversation_collections cc USING conversations c
         WHERE cc.conversation_id = c.id AND c.id = $1 AND c.owner_id = $2
           AND NOT (cc.collection_id = ANY($3))",
    )
    .bind(chat)
    .bind(user.id)
    .bind(&st.collections)
    .execute(pool)
    .await?;
    if !st.connections_off.is_empty() {
        sqlx::query(
            "INSERT INTO conversation_connections_off (conversation_id, connection_id)
             SELECT $1, id FROM connections WHERE id = ANY($3) AND (owner_id = $2 OR owner_id IS NULL)
             ON CONFLICT DO NOTHING",
        )
        .bind(chat)
        .bind(user.id)
        .bind(&st.connections_off)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Waits for the run's turn to end, stopping it at the run's deadline as Stop does.
/// A Stop that fails is tried again against the same turn on the next look, and the
/// run keeps its place until the turn has really ended: a turn that was stopped
/// renews its lease no more, so it ends within the lease. Returns whether it was
/// stopped at the time limit.
async fn watch(s: &AppState, owner: Uuid, chat: Uuid, generation: Uuid, run: Uuid) -> bool {
    let pool = &s.store.pool;
    let mut stopped = false;
    loop {
        let state: Result<(bool, bool), _> = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = $1 AND active_generation = $2
                           AND generation_expires > clock_timestamp()),
                    COALESCE((SELECT deadline_at <= NOW() FROM routine_runs WHERE id = $3), TRUE)",
        )
        .bind(chat)
        .bind(generation)
        .bind(run)
        .fetch_one(pool)
        .await;
        let due = match state {
            Ok((false, _)) => break,
            Ok((true, due)) => due,
            Err(error) => {
                tracing::warn!(chat = %chat, "routines: could not look at a run: {error}");
                false
            }
        };
        if !stopped && due {
            match lifecycle::request_stop(s, owner, chat, generation).await {
                Ok(()) => {
                    tracing::info!(chat = %chat, "a routine's run reached its time limit");
                    stopped = true;
                }
                Err(error) => {
                    tracing::warn!(chat = %chat, "routines: could not stop a run, trying again: {}", error.1)
                }
            }
        }
        tokio::time::sleep(WATCH_EVERY).await;
    }
    stopped
}

/// Records how a run whose turn has ended went, from its chat.
pub async fn settle(s: &AppState, run: Uuid, timed_out: bool) -> Result<(), sqlx::Error> {
    let pool = &s.store.pool;
    let Some(row) = sqlx::query(
        "SELECT x.owner_id, x.conversation_id, x.quiet_reason, x.waiting, x.card_id, r.minutes
         FROM routine_runs x JOIN routines r ON r.id = x.routine_id WHERE x.id = $1 AND x.status = 'running'",
    )
    .bind(run)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    let owner: Uuid = row.get("owner_id");
    let chat: Option<Uuid> = row.get("conversation_id");
    // A replica that stopped left its turn's lease to run out; recover it first.
    let _ = s.store.recover_expired(owner).await;
    let reply = match chat {
        Some(chat) => sqlx::query(
            "SELECT m.status, m.error_message, m.content, m.activity, c.active_generation IS NOT NULL AS going
             FROM conversations c JOIN messages m ON m.id = c.selected_leaf_id AND m.role = 'assistant'
             WHERE c.id = $1",
        )
        .bind(chat)
        .fetch_optional(pool)
        .await?,
        None => None,
    };
    if reply.as_ref().is_some_and(|r| r.get::<bool, _>("going")) {
        // Still going: a later tick looks again.
        return Ok(());
    }
    let waiting: Option<Value> = row.get("waiting");
    let quiet: Option<String> = row.get("quiet_reason");
    let ending = match &reply {
        Some(r) => {
            let status: String = r.get("status");
            let error: Option<String> = r.get("error_message");
            let content: String = r.get("content");
            let activity: Option<Value> = r.get("activity");
            let asked = activity
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|e| e["kind"] == "question"));
            ending(&Seen {
                status: &status,
                error: error.as_deref(),
                content: &content,
                asked,
                waiting: waiting.as_ref(),
                quiet: quiet.as_deref(),
                timed_out,
                minutes: row.get("minutes"),
            })
        }
        None => Ending::new(Outcome::Failed, "The run's chat is gone"),
    };
    // A pickup run's card is left in a column that says how the run went.
    let ending = match row.get::<Option<Uuid>, _>("card_id") {
        Some(card) => {
            pickup::settle_card(
                pool,
                run,
                card,
                ending,
                pickup::Turn {
                    waiting: waiting
                        .as_ref()
                        .map(|w| w["label"].as_str().unwrap_or("a tool").to_owned()),
                    timed_out,
                    minutes: row.get("minutes"),
                    started: chat.is_some(),
                },
            )
            .await
        }
        None => ending,
    };
    end(s, run, &ending, None).await
}

/// Records a run's ending as `finish` does, then deletes the chats of quiet runs that
/// left the history unopened.
pub async fn end(
    s: &AppState,
    run: Uuid,
    ending: &Ending,
    pause: Option<&str>,
) -> Result<(), sqlx::Error> {
    let dropped = finish(&s.store.pool, run, ending, pause).await?;
    super::forget_chats(&s.store, &dropped).await;
    Ok(())
}

/// Records a run's ending, counts failures in a row (three pause the routine), and
/// shows its chat unless the run had nothing to report. Keeps the newest KEEP_RUNS
/// runs; returns the chats, with their owner, of the quiet runs that dropped off
/// unopened, for the caller to delete.
pub async fn finish(
    pool: &PgPool,
    run: Uuid,
    ending: &Ending,
    pause: Option<&str>,
) -> Result<Vec<(Uuid, Uuid)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some((routine, chat)) = sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
        "UPDATE routine_runs SET status = $2, summary = $3, ended_at = NOW()
         WHERE id = $1 AND status = 'running' RETURNING routine_id, conversation_id",
    )
    .bind(run)
    .bind(ending.outcome.name())
    .bind(&ending.summary)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(vec![]);
    };
    // Failed runs in a row; a skipped one or a failure Chat caused leaves the count.
    let failures = match (ending.outcome, ending.counts) {
        (Outcome::Failed, true) => "failures + 1",
        (Outcome::Failed, false) | (Outcome::Skipped, _) => "failures",
        _ => "0",
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE routines SET failures = {failures},
           status = CASE WHEN status = 'on' AND ($2::text IS NOT NULL OR {failures} >= $3) THEN 'paused' ELSE status END,
           paused_reason = CASE WHEN status = 'on' AND $2::text IS NOT NULL THEN $2
                                WHEN status = 'on' AND {failures} >= $3 THEN 'failures' ELSE paused_reason END,
           updated_at = NOW()
         WHERE id = $1"
    )))
    .bind(routine)
    .bind(pause)
    .bind(FAILURES_TO_PAUSE)
    .execute(&mut *tx)
    .await?;
    if let Some(chat) = chat {
        sqlx::query("UPDATE conversations SET archived = $2 WHERE id = $1")
            .bind(chat)
            .bind(ending.outcome == Outcome::Quiet)
            .execute(&mut *tx)
            .await?;
    }
    let dropped: Vec<(Uuid, Uuid)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH gone AS (
           DELETE FROM routine_runs WHERE routine_id = $1 AND status <> 'running' AND id NOT IN
             (SELECT id FROM routine_runs WHERE routine_id = $1 ORDER BY started_at DESC LIMIT $2)
           RETURNING owner_id, conversation_id, status, seen_at)
         SELECT owner_id, conversation_id FROM gone WHERE {}",
        super::FORGOTTEN
    )))
    .bind(routine)
    .bind(KEEP_RUNS)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!(run = %run, outcome = ending.outcome.name(), "a routine's run ended");
    Ok(dropped)
}

/// "Run now": a run of the person's routine, started here at once if this replica
/// has room. Returns the run; for a board's pickup, the run of the first card it
/// took, if one could start at once.
pub async fn run_now(s: &AppState, owner: Uuid, routine: Uuid) -> Result<Option<Uuid>, ApiError> {
    let gateway = s
        .gateway
        .clone()
        .ok_or_else(crate::gateway::not_configured)?;
    let pool = &s.store.pool;
    let settings = settings(pool).await?;
    if super::one(pool, owner, routine).await?.kind == "board" {
        return pickup::pick_up_now(s, owner, routine).await;
    }
    let Some(place) = s.routines.try_take(settings.at_once as usize) else {
        return Err(ApiError::too_many(
            "Chat is running as many routines as it may at once. Try again in a minute.",
        ));
    };
    let run = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM routines WHERE id = $1 AND owner_id = $2 FOR UPDATE",
    )
    .bind(routine)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?;
    match status.as_deref() {
        None => return Err(ApiError::not_found()),
        Some("ended") => {
            return Err(ApiError::conflict(
                "This routine has ended. Renew it first.",
            ))
        }
        _ => {}
    }
    let inserted = sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at, by_hand)
         SELECT $1, id, owner_id, NOW() + make_interval(mins => minutes), TRUE FROM routines WHERE id = $2
         ON CONFLICT (routine_id) WHERE status = 'running' DO NOTHING",
    )
    .bind(run)
    .bind(routine)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(ApiError::conflict("This routine is running now"));
    }
    sqlx::query("UPDATE routines SET last_run_at = NOW() WHERE id = $1")
        .bind(routine)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    start(s, gateway, run, place);
    Ok(Some(run))
}

/// What the run's step that waits for the person shows on the routine's page.
pub fn waiting_step(
    label: &str,
    connection: Option<Uuid>,
    tool: Option<&str>,
    grantable: bool,
) -> Value {
    json!({"label": label, "connectionId": connection, "tool": tool, "grantable": grantable})
}
