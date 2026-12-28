//! A board's pickup: a routine of kind `board` by which the assistant works the cards
//! of one project's board on its own, as the person, while they are away. A person
//! hands a card over, or the routine's scheduled slots take the top cards of Up next
//! that a person put there (never one the assistant added on its own, which may have
//! come from a page it read). A card handed over or taken waits in the queue
//! (`project_cards.queued_for`) until the routine has no run going: one card at a
//! time per person and board. Each run is an ordinary routine run with every limit a
//! routine has, in a new chat in the project, or the card's own chat from its last
//! pickup run when the person answered its question.
//!
//! How a run ends decides where its card goes, so a card the assistant took never
//! sits in Now with nobody on it: done when the model marked it done, Needs you with
//! a line saying why in every other case, and back where it was when the run never
//! started. Answering such a card sends it to Up next with the answer on it: waiting
//! for the person's pickup when that pickup will take it, otherwise with a line that
//! says why the assistant does not go on and what to do (`answer`).

use super::run::{self, Ending, NotStarted, Outcome, Starting};
use super::tools::one_line;
use super::{available, limits, person, reply, settings, NAME_CHARS};
use crate::background::identity_of;
use crate::board::{self, Actor, Change, Was};
use crate::error::ApiError;
use crate::gateway::Gateway;
use crate::{launch_turn, models, AppState, Launch, Started};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::HashSet;
use uuid::Uuid;

/// The line on a card that waited for a pickup when the pickup ended.
pub const ENDED_WAITING: &str =
    "Pickup for this board ended before the assistant took this card. Renew it and hand the card over, or take the card.";
/// The line on a card that waited for a pickup when its person turned it off.
pub const TURNED_OFF_WAITING: &str =
    "Pickup for this board was turned off before the assistant took this card. Hand the card over again, or take it.";

/// The line on a card a run worked when its person turned the pickup off.
pub const TURNED_OFF_WORKING: &str =
    "Pickup for this board was turned off while the assistant worked this card. Its chat has what it did: take the card to go on.";
/// The line on a card a run left in Needs you when its person turned the pickup off.
pub const TURNED_OFF_ASKING: &str =
    "Pickup for this board was turned off before its question was answered. Its chat has what it did: take the card to go on.";

/// How many cards a slot takes when the person does not say.
pub const DEFAULT_CARDS: i32 = 1;
pub const MAX_CARDS: i32 = 5;

/// The name of a board's pickup, made from its project's name.
pub fn name_for(project: &str) -> String {
    one_line(&format!("Board pickup: {}", project.trim()), NAME_CHARS)
}

// ---------------------------------------------------------------------------------
// The queue.

/// Queues the top `n` cards of Up next for a scheduled slot of the routine: cards a
/// person put there, nobody is on and that wait for nobody yet. A routine whose
/// person can no longer open the project pauses instead. Returns the cards queued.
pub async fn queue_slot(
    tx: &mut PgConnection,
    routine: Uuid,
    owner: Uuid,
    project: Option<Uuid>,
    n: i32,
) -> Result<u64, sqlx::Error> {
    let Some(project) = project else {
        return Ok(0);
    };
    let visible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM projects p WHERE p.id = $2 AND {})",
        crate::projects::VISIBLE
    )))
    .bind(owner)
    .bind(project)
    .fetch_one(&mut *tx)
    .await?;
    if !visible {
        sqlx::query(
            "UPDATE routines SET status = 'paused', paused_reason = 'project', updated_at = NOW()
             WHERE id = $1 AND status = 'on'",
        )
        .bind(routine)
        .execute(&mut *tx)
        .await?;
        return Ok(0);
    }
    let done = sqlx::query(
        "UPDATE project_cards SET queued_for = $1, queued_at = clock_timestamp(), queued_hand = FALSE
         WHERE id IN (SELECT id FROM project_cards
                      WHERE project_id = $2 AND status = 'next' AND worker IS NULL AND queued_for IS NULL
                        AND next_by = 'person' AND NOT EXISTS (SELECT 1 FROM routine_runs x
                            WHERE x.card_id = project_cards.id AND x.status = 'running')
                      ORDER BY position, created_at, id LIMIT $3 FOR UPDATE SKIP LOCKED)",
    )
    .bind(routine)
    .bind(project)
    .bind(i64::from(n.clamp(1, MAX_CARDS)))
    .execute(&mut *tx)
    .await?;
    Ok(done.rows_affected())
}

/// Puts a card in the routine's queue as handed over by its person.
async fn queue_hand(pool: &PgPool, routine: Uuid, card: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE project_cards SET queued_for = $1, queued_at = clock_timestamp(), queued_hand = TRUE
         WHERE id = $2 AND (queued_for IS NULL OR queued_for = $1)",
    )
    .bind(routine)
    .bind(card)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Starts runs for up to `limit` queued cards, oldest first, of board routines that
/// have no run going, have not ended and are on or paused by their person, whose
/// person may sign in and has used Chat within `idle_days`; only `routine`'s when
/// given. A card being worked in a live turn waits. Each run takes its card out of
/// the queue. Rows another replica holds are skipped. Returns the new runs.
pub async fn claim_cards(
    pool: &PgPool,
    limit: i64,
    idle_days: i32,
    routine: Option<Uuid>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    if limit <= 0 {
        return Ok(vec![]);
    }
    let mut tx = pool.begin().await?;
    // A routine's later cards come in the same rows; more rows than room, so that
    // other routines' cards are not left out by them.
    let rows = sqlx::query(
        "SELECT c.id AS card, c.queued_hand, r.id AS routine, r.owner_id, r.minutes
         FROM project_cards c
         JOIN routines r ON r.id = c.queued_for
         JOIN users u ON u.id = r.owner_id AND u.enabled
         LEFT JOIN conversations v ON v.id = c.chat_id
         WHERE r.kind = 'board' AND r.ends_at > NOW()
           AND (r.status = 'on' OR (r.status = 'paused' AND r.paused_reason = 'person'))
           AND GREATEST(COALESCE(u.last_active_at, '-infinity'), COALESCE(u.last_sign_in_at, '-infinity'))
               >= NOW() - make_interval(days => $2)
           AND c.status NOT IN ('done', 'dismissed')
           AND NOT COALESCE(v.active_generation IS NOT NULL AND v.generation_expires > clock_timestamp(), FALSE)
           AND NOT EXISTS (SELECT 1 FROM routine_runs x WHERE x.routine_id = r.id AND x.status = 'running')
           AND NOT EXISTS (SELECT 1 FROM routine_runs x WHERE x.card_id = c.id AND x.status = 'running')
           AND ($3::uuid IS NULL OR r.id = $3)
         ORDER BY c.queued_at, c.position, c.id LIMIT $1
         FOR UPDATE OF c, r SKIP LOCKED",
    )
    .bind(limit.saturating_mul(4))
    .bind(idle_days)
    .bind(routine)
    .fetch_all(&mut *tx)
    .await?;
    let mut runs = vec![];
    let mut taken = HashSet::new();
    for row in rows {
        let routine: Uuid = row.get("routine");
        if runs.len() as i64 >= limit || !taken.insert(routine) {
            continue;
        }
        let run = Uuid::new_v4();
        let card: Uuid = row.get("card");
        // One running run per routine and per card: a card another run holds, from
        // its claim until it ends, waits in the queue.
        let inserted = sqlx::query(
            "INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at, by_hand, card_id)
             VALUES ($1, $2, $3, NOW() + make_interval(mins => $4), $5, $6)
             ON CONFLICT DO NOTHING",
        )
        .bind(run)
        .bind(routine)
        .bind(row.get::<Uuid, _>("owner_id"))
        .bind(row.get::<i32, _>("minutes"))
        .bind(row.get::<bool, _>("queued_hand"))
        .bind(card)
        .execute(&mut *tx)
        .await?;
        if inserted.rows_affected() == 0 {
            continue;
        }
        sqlx::query(
            "UPDATE project_cards SET queued_for = NULL, queued_at = NULL, queued_hand = FALSE WHERE id = $1",
        )
        .bind(card)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE routines SET last_run_at = NOW() WHERE id = $1")
            .bind(routine)
            .execute(&mut *tx)
            .await?;
        runs.push(run);
    }
    tx.commit().await?;
    Ok(runs)
}

/// Starts the routine's oldest queued card here at once, when this replica has room
/// and the routine no run going; otherwise the worker's next tick does.
pub async fn start_queued(s: &AppState, routine: Uuid) -> Option<Uuid> {
    let gateway = s.gateway.clone()?;
    let settings = settings(&s.store.pool).await.ok()?;
    let place = s.routines.try_take(settings.at_once as usize)?;
    match claim_cards(&s.store.pool, 1, settings.idle_days, Some(routine)).await {
        Ok(runs) => {
            let run = *runs.first()?;
            run::start(s, gateway, run, place);
            Some(run)
        }
        Err(error) => {
            tracing::warn!(routine = %routine, "routines: could not start a queued card: {error}");
            None
        }
    }
}

/// Run now for a board's pickup: its slot comes now, and the first card it takes
/// starts here if there is room.
pub async fn pick_up_now(
    s: &AppState,
    owner: Uuid,
    routine: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    let pool = &s.store.pool;
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT status, paused_reason, project_id, cards_per_slot FROM routines
         WHERE id = $1 AND owner_id = $2 FOR UPDATE",
    )
    .bind(routine)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(ApiError::not_found());
    };
    stands(
        row.get::<String, _>("status").as_str(),
        row.get::<Option<String>, _>("paused_reason").as_deref(),
    )?;
    queue_slot(
        &mut tx,
        routine,
        owner,
        row.get("project_id"),
        row.get("cards_per_slot"),
    )
    .await?;
    let waiting: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM project_cards WHERE queued_for = $1")
            .bind(routine)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    if waiting == 0 {
        return Err(ApiError::conflict(
            "No card waits for pickup. A scheduled pickup takes only cards a person put in Up next.",
        ));
    }
    Ok(start_queued(s, routine).await)
}

/// Whether a board's pickup takes cards now: not when it has ended, or is paused for
/// anything but its person's own pause.
fn stands(status: &str, paused: Option<&str>) -> Result<(), ApiError> {
    match (status, paused) {
        ("ended", _) => Err(ApiError::conflict(
            "Pickup for this board has ended. Renew it first.",
        )),
        ("paused", Some(reason)) if reason != "person" => Err(ApiError::conflict(
            "Pickup for this board is paused. Resume it first.",
        )),
        _ => Ok(()),
    }
}

/// Whether the card's chat came from a pickup run of it: a card such a run left in
/// Needs you, whose answer `answer` sends on.
pub async fn asked_by_pickup(
    pool: &PgPool,
    project: Uuid,
    card: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM project_cards c
                        JOIN routine_runs x ON x.card_id = c.id AND x.conversation_id = c.chat_id
                        WHERE c.id = $1 AND c.project_id = $2)",
    )
    .bind(card)
    .bind(project)
    .fetch_one(pool)
    .await
}

/// Where an answer to a card a pickup run asked sends it.
#[derive(Debug, PartialEq)]
pub struct AfterAnswer {
    /// The pickup it waits for: the answering person's own, whose run asked.
    pub queue: Option<Uuid>,
    /// Whether that pickup starts it: on, or paused by its person, who still hand
    /// cards over.
    pub starts: bool,
    /// Why the assistant does not go on, and what to do; empty when it goes on.
    pub line: String,
}

/// The pickup of the card's chat as an answer finds it.
#[derive(Debug, Default)]
pub struct AnswerAt {
    /// Routines run on this server.
    pub available: bool,
    /// The answering person is the one whose run asked.
    pub theirs: bool,
    pub answerer: String,
    /// Whose run asked.
    pub owner: String,
    /// That person's pickup for the board: its id, status and why it is paused.
    pub routine: Option<(Uuid, String, Option<String>)>,
}

/// Decides where an answer sends a card a pickup run asked: back to the asking
/// person's pickup when it starts it, waiting for it when it is paused, and otherwise
/// to Up next with a line saying why and what to do. The answer stays on the card.
pub fn after_answer(at: &AnswerAt) -> AfterAnswer {
    let line = |text: String| AfterAnswer {
        queue: None,
        starts: false,
        line: one_line(&text, board::MAX_PROGRESS),
    };
    if !at.theirs {
        return line(format!(
            "Answered by {}; the run that asked was {}’s, whose pickup can take the card at its next time. To go on now, hand it over or take it.",
            at.answerer, at.owner
        ));
    }
    if !at.available {
        return line("Answered. Pickup is off on this server: take the card to go on.".into());
    }
    match &at.routine {
        None => line(
            "Answered. Pickup for this board is off: turn it on and hand the card over, or take the card."
                .into(),
        ),
        Some((_, status, _)) if status == "ended" => line(
            "Answered. Your pickup for this board has ended: renew it and hand the card over, or take the card."
                .into(),
        ),
        Some((id, status, paused)) if status == "paused" && paused.as_deref() != Some("person") => {
            AfterAnswer {
                queue: Some(*id),
                starts: false,
                line: "Answered. Your pickup for this board is paused: resume it to go on, or take the card."
                    .into(),
            }
        }
        Some((id, ..)) => AfterAnswer {
            queue: Some(*id),
            starts: true,
            line: String::new(),
        },
    }
}

/// A person answers a card a pickup run left in Needs you, or picks Go on. The card
/// goes to Up next with the answer on it, never to Now with nothing running: waiting
/// for the asking person's pickup, which starts it at once when there is room and
/// goes on in the same chat, or with a line that says why the assistant does not go
/// on and what to do.
pub async fn answer(
    s: &AppState,
    user: Uuid,
    project: Uuid,
    card: Uuid,
    mut change: Change,
) -> Result<(), ApiError> {
    let pool = &s.store.pool;
    let available = available(s).await;
    let row = sqlx::query(
        "SELECT v.owner_id = $1 AS theirs,
                COALESCE(NULLIF(a.display_name, ''), a.username) AS answerer,
                COALESCE(NULLIF(o.display_name, ''), o.username) AS owner,
                r.id AS routine, r.status, r.paused_reason, r.ends_at > NOW() AS current
         FROM project_cards c
         JOIN conversations v ON v.id = c.chat_id
         JOIN users o ON o.id = v.owner_id
         JOIN users a ON a.id = $1
         LEFT JOIN routines r ON r.owner_id = v.owner_id AND r.project_id = c.project_id AND r.kind = 'board'
         WHERE c.id = $2 AND c.project_id = $3",
    )
    .bind(user)
    .bind(card)
    .bind(project)
    .fetch_optional(pool)
    .await?;
    let at = match &row {
        Some(row) => AnswerAt {
            available,
            theirs: row.get("theirs"),
            answerer: row.get("answerer"),
            owner: row.get("owner"),
            routine: row.get::<Option<Uuid>, _>("routine").map(|id| {
                let current: bool = row.get::<Option<bool>, _>("current").unwrap_or(false);
                let status: String = row.get("status");
                (
                    id,
                    if current { status } else { "ended".into() },
                    row.get("paused_reason"),
                )
            }),
        },
        None => AnswerAt::default(),
    };
    let after = after_answer(&at);
    change.status = Some("next".into());
    if !after.line.is_empty() {
        change.progress = Some(after.line.clone());
    }
    let mut tx = pool.begin().await?;
    board::lock(&mut tx, user, project).await?;
    board::change_in(&mut tx, project, card, Actor::person(user), change).await?;
    if let Some(routine) = after.queue {
        sqlx::query(
            "UPDATE project_cards SET queued_for = $1, queued_at = clock_timestamp(), queued_hand = TRUE
             WHERE id = $2 AND (queued_for IS NULL OR queued_for = $1)",
        )
        .bind(routine)
        .bind(card)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if let (Some(routine), true) = (after.queue, after.starts) {
        start_queued(s, routine).await;
    }
    Ok(())
}

/// The routine was deleted while a run worked the card or the card waited in Needs
/// you for an answer to one of its runs: the card goes to Up next with a line saying
/// so, since nothing would go on with it in Now or with an answer.
pub async fn turned_off(pool: &PgPool, owner: Uuid, card: Uuid, chat: Uuid) {
    let moved = async {
        let mut tx = pool.begin().await?;
        let Some(project): Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM project_cards WHERE id = $1")
                .bind(card)
                .fetch_optional(&mut *tx)
                .await?
        else {
            return Ok(());
        };
        board::lock_board(&mut tx, project).await?;
        let Some(was) = board::where_is(&mut tx, card).await? else {
            return Ok(());
        };
        let line = match was.status.as_str() {
            "doing" if was.worker.as_deref() == Some("assistant") => TURNED_OFF_WORKING,
            "waiting" => TURNED_OFF_ASKING,
            _ => return Ok(()),
        };
        if was.chat_id == Some(chat) {
            board::change_in(
                &mut tx,
                project,
                card,
                Actor::assistant(owner),
                Change {
                    status: Some("next".into()),
                    progress: Some(line.into()),
                    ..Default::default()
                },
            )
            .await?;
        }
        tx.commit().await?;
        Ok::<(), ApiError>(())
    }
    .await;
    if let Err(error) = moved {
        tracing::warn!(card = %card, "routines: could not move a card whose pickup was deleted: {}", error.1);
    }
}

// ---------------------------------------------------------------------------------
// A run on a card.

/// Starts a pickup run's turn: in the card's chat from its last pickup run when that
/// is the person's, otherwise in a new chat in the project titled from the card. The
/// card is linked to the chat as starting it with the assistant does: to Now, with
/// the assistant on it. Returns the chat and the turn's generation.
pub(super) async fn begin(
    s: &AppState,
    gateway: Gateway,
    st: &Starting,
) -> Result<(Uuid, Uuid), NotStarted> {
    let pool = &s.store.pool;
    let Some(card) = st.run.card.as_ref() else {
        return Err(Ending::new(Outcome::Failed, "The run has no card").into());
    };
    let Some(user) = identity_of(pool, st.owner).await? else {
        return Err(Ending {
            counts: false,
            ..Ending::new(Outcome::Skipped, "The account is turned off")
        }
        .into());
    };
    let Some(project) = st.project else {
        return Err(Ending::new(Outcome::Failed, "The board's project is gone").into());
    };
    if board::visible(pool, st.owner, project).await.is_err() {
        return Err(NotStarted {
            ending: Ending::new(
                Outcome::Failed,
                "You can no longer open the board's project",
            ),
            pause: Some("project"),
        });
    }
    let now = sqlx::query(
        "SELECT c.status, c.chat_id, c.answer, c.answered_at, c.answered_by = $2 AS own_answer,
                (SELECT COALESCE(NULLIF(a.display_name, ''), a.username) FROM users a WHERE a.id = c.answered_by) AS answerer,
                COALESCE(v.active_generation IS NOT NULL AND v.generation_expires > clock_timestamp(), FALSE) AS live,
                v.owner_id = $2 AND EXISTS (SELECT 1 FROM routine_runs x
                    WHERE x.card_id = c.id AND x.conversation_id = c.chat_id AND x.id <> $3) AS ours,
                (SELECT MAX(x.ended_at) FROM routine_runs x WHERE x.card_id = c.id AND x.id <> $3) AS last_end
         FROM project_cards c LEFT JOIN conversations v ON v.id = c.chat_id
         WHERE c.id = $1 AND c.project_id = $4",
    )
    .bind(card.id)
    .bind(st.owner)
    .bind(st.run.id)
    .bind(project)
    .fetch_optional(pool)
    .await?;
    let Some(now) = now else {
        return Err(skipped("The card was deleted before the run started"));
    };
    if matches!(
        now.get::<String, _>("status").as_str(),
        "done" | "dismissed"
    ) {
        return Err(skipped("The card was done before the run started"));
    }
    if now.get::<bool, _>("live") {
        return Err(skipped("Another chat was working the card"));
    }
    let earlier = now
        .get::<Option<bool>, _>("ours")
        .unwrap_or(false)
        .then(|| now.get::<Option<Uuid>, _>("chat_id"))
        .flatten();
    let preferences = models::preferences(pool, st.owner).await;
    let (chat, content) = match earlier {
        Some(chat) => {
            let answer: String = now.get("answer");
            let answered: Option<chrono::DateTime<chrono::Utc>> = now.get("answered_at");
            let last: Option<chrono::DateTime<chrono::Utc>> = now.get("last_end");
            let fresh = !answer.is_empty()
                && answer != GO_ON
                && answered.is_some_and(|a| last.is_none_or(|l| a > l));
            // Another member's answer is passed on as theirs, never as the owner's.
            let own: Option<bool> = now.get("own_answer");
            let answerer: Option<String> = now.get("answerer");
            let content = if fresh {
                match (own, answerer) {
                    (Some(true), _) => format!("Go on with the card. My answer: {answer}"),
                    (_, Some(who)) => format!("Go on with the card. {who} answered: {answer}"),
                    _ => format!("Go on with the card. The answer on it: {answer}"),
                }
            } else {
                "Go on with the card.".to_owned()
            };
            (chat, content)
        }
        None => {
            let chat = s
                .store
                .create_with_effort(
                    st.owner,
                    &one_line(&card.title, 160),
                    &st.model,
                    preferences.reasoning_effort,
                )
                .await
                .map_err(|e| Ending::new(Outcome::Failed, e.1))?
                .id;
            (chat, format!("Work on the card “{}”.", card.title.trim()))
        }
    };
    sqlx::query("UPDATE routine_runs SET conversation_id = $2 WHERE id = $1")
        .bind(st.run.id)
        .bind(chat)
        .execute(pool)
        .await?;
    let started = async {
        // A new chat gets the routine's settings; an earlier one is narrowed to
        // what the routine allows now, which may have changed since it asked.
        match earlier {
            None => run::prepare(s, &user, chat, st).await?,
            Some(_) => run::narrow(s, &user, chat, st).await?,
        }
        link(pool, st, project, card.id, chat).await?;
        let overrides = models::ParameterOverrides {
            system_prompt: Some(preferences.system_prompt.clone()).filter(|t| !t.is_empty()),
            temperature: Some(preferences.temperature),
            top_p: Some(preferences.top_p),
            max_tokens: Some(preferences.max_tokens).filter(|t| *t > 0),
            reasoning_effort: Some(preferences.reasoning_effort),
        };
        let launch = Launch {
            content,
            model: st.model.clone(),
            attachment_ids: vec![],
            overrides,
            variant: None,
        };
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
        if earlier.is_none() {
            // A chat that never got its message is not left behind.
            let _ = sqlx::query(
                "DELETE FROM conversations c WHERE id = $1 AND owner_id = $2
                 AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id)",
            )
            .bind(chat)
            .bind(st.owner)
            .execute(pool)
            .await;
        }
        return Err(run::not_started(&error).into());
    }
    // Hidden from the chat list while it runs, as a routine's run is; the card's link
    // opens it all the same.
    let generation: Option<Uuid> = sqlx::query_scalar(
        "UPDATE conversations SET archived = TRUE WHERE id = $1 RETURNING active_generation",
    )
    .bind(chat)
    .fetch_optional(pool)
    .await?
    .flatten();
    Ok((chat, generation.unwrap_or_default()))
}

fn skipped(why: &str) -> NotStarted {
    Ending {
        counts: false,
        ..Ending::new(Outcome::Skipped, why)
    }
    .into()
}

/// Links the card to the run's chat with the assistant on it, keeping where it was
/// for putting it back. A card already in Now in this chat stays as it is.
async fn link(
    pool: &PgPool,
    st: &Starting,
    project: Uuid,
    card: Uuid,
    chat: Uuid,
) -> Result<(), ApiError> {
    let mut tx = pool.begin().await?;
    board::lock_board(&mut tx, project).await?;
    let was = board::where_is(&mut tx, card)
        .await?
        .ok_or_else(|| ApiError::conflict("The card was deleted"))?;
    sqlx::query("UPDATE routine_runs SET card_from = $2 WHERE id = $1")
        .bind(st.run.id)
        .bind(serde_json::to_value(&was).unwrap_or(Value::Null))
        .execute(&mut *tx)
        .await?;
    let linked = was.status == "doing"
        && was.chat_id == Some(chat)
        && was.worker.as_deref() == Some("assistant");
    if !linked {
        // A question it was waiting on is put away: the run starts from the card.
        let waiting = was.status == "waiting";
        board::change_in(
            &mut tx,
            project,
            card,
            Actor::assistant(st.owner),
            Change {
                chat_id: Some(chat),
                question: waiting.then(String::new),
                options: waiting.then(Vec::new),
                ..Default::default()
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// How a pickup run's turn went, beside the run's own ending.
#[derive(Debug, Default)]
pub struct Turn {
    /// The step it waited at for the person's say when it ended.
    pub waiting: Option<String>,
    pub timed_out: bool,
    pub minutes: i32,
    /// Whether it got as far as its chat.
    pub started: bool,
}

/// The card as the run ends.
#[derive(Debug)]
pub struct CardNow {
    pub title: String,
    pub status: String,
    pub question: String,
    /// In this run's chat with the assistant on it.
    pub ours: bool,
}

/// What a run's ending does to its card.
#[derive(Debug, PartialEq)]
pub enum CardMove {
    /// Where it is: done, asking, or moved by a person meanwhile.
    Leave,
    /// To Needs you, with this line as what it asks.
    Ask(String),
    /// Back where it was before the run, with this progress note.
    PutBack(String),
    /// Where it is, with this progress note.
    Note(String),
}

/// "The assistant did not start. You need to sign in."
fn did_not_start(summary: &str) -> String {
    let why = summary
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .trim_end_matches('.');
    if why.is_empty() {
        return "The assistant did not start.".into();
    }
    one_line(&format!("The assistant did not start. {why}."), 200)
}

/// Decides how a pickup run ended from the run's own ending and where its card is,
/// and what to do with the card.
pub fn card_ending(generic: Ending, turn: &Turn, card: &CardNow) -> (Ending, CardMove) {
    if !turn.started {
        let note = did_not_start(&generic.summary);
        return (generic, CardMove::Note(note));
    }
    if generic.outcome == Outcome::Skipped {
        let note = did_not_start(&generic.summary);
        let mv = if card.ours {
            CardMove::PutBack(note)
        } else {
            CardMove::Note(note)
        };
        return (generic, mv);
    }
    let title = one_line(&card.title, 120);
    if let Some(label) = &turn.waiting {
        let ending = Ending::new(Outcome::Needs, format!("Needs your say: {label}"));
        let mv = if card.ours && card.status == "doing" {
            CardMove::Ask(one_line(
                &format!("A step needs your say: {label}. Its chat has the details."),
                400,
            ))
        } else {
            CardMove::Leave
        };
        return (ending, mv);
    }
    match card.status.as_str() {
        "done" => (
            Ending::new(Outcome::Reported, format!("Marked “{title}” done")),
            CardMove::Leave,
        ),
        "waiting" if card.ours => (
            Ending::new(
                Outcome::Needs,
                if card.question.is_empty() {
                    format!("“{title}” has a question for you")
                } else {
                    card.question.clone()
                },
            ),
            CardMove::Leave,
        ),
        "doing" if card.ours => match generic.outcome {
            Outcome::Stopped if turn.timed_out => {
                let line = format!(
                    "The assistant stopped at the {}-minute limit. Its chat has what it did.",
                    turn.minutes
                );
                (generic, CardMove::Ask(line))
            }
            Outcome::Stopped => (
                generic,
                CardMove::Ask(
                    "The assistant was stopped before it finished. Its chat has what it did."
                        .into(),
                ),
            ),
            Outcome::Failed => {
                let line = one_line(
                    &format!("The assistant's run failed: {}", generic.summary),
                    400,
                );
                (generic, CardMove::Ask(line))
            }
            _ => (
                Ending::new(
                    Outcome::Needs,
                    format!("Stopped without marking “{title}” done"),
                ),
                CardMove::Ask(
                    "The assistant stopped without marking this card done. Its chat has what it did."
                        .into(),
                ),
            ),
        },
        _ => (generic, CardMove::Leave),
    }
}

/// The one answer offered under a line that says why the assistant stopped.
pub const GO_ON: &str = "Go on";

/// Moves a card to Needs you with `line` as why the assistant stopped, as the
/// assistant, with Go on as the answer to pick.
async fn ask(
    tx: &mut PgConnection,
    project: Uuid,
    card: Uuid,
    owner: Uuid,
    line: &str,
) -> Result<(), ApiError> {
    board::change_in(
        tx,
        project,
        card,
        Actor::assistant(owner),
        Change {
            question: Some(one_line(line, board::MAX_QUESTION)),
            options: Some(vec![GO_ON.into()]),
            ..Default::default()
        },
    )
    .await
}

/// Does what a run's ending does to its card, under the board's lock.
async fn apply(pool: &PgPool, run: Uuid, card: Uuid, mv: &CardMove) -> Result<(), ApiError> {
    if *mv == CardMove::Leave {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    let Some(row) = sqlx::query(
        "SELECT c.project_id, x.owner_id, x.card_from FROM project_cards c, routine_runs x
         WHERE c.id = $1 AND x.id = $2",
    )
    .bind(card)
    .bind(run)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(());
    };
    let project: Uuid = row.get("project_id");
    let owner: Uuid = row.get("owner_id");
    board::lock_board(&mut tx, project).await?;
    let was: Option<Was> = row
        .get::<Option<Value>, _>("card_from")
        .and_then(|v| serde_json::from_value(v).ok());
    match (mv, was) {
        (CardMove::Ask(line), _) => ask(&mut tx, project, card, owner, line).await?,
        (CardMove::PutBack(note), Some(was)) => {
            board::put_back(&mut tx, project, card, &was, Actor::assistant(owner), note).await?
        }
        (CardMove::PutBack(note) | CardMove::Note(note), _) => {
            board::note_progress(&mut tx, card, note).await?
        }
        (CardMove::Leave, _) => {}
    }
    tx.commit().await?;
    Ok(())
}

/// Leaves a pickup run's card where its ending says, and returns the run's ending.
pub(super) async fn settle_card(
    pool: &PgPool,
    run: Uuid,
    card: Uuid,
    generic: Ending,
    turn: Turn,
) -> Ending {
    let now = sqlx::query(
        "SELECT c.title, c.status, c.question,
                c.chat_id IS NOT DISTINCT FROM x.conversation_id AND c.worker = 'assistant' AS ours
         FROM project_cards c, routine_runs x WHERE c.id = $1 AND x.id = $2",
    )
    .bind(card)
    .bind(run)
    .fetch_optional(pool)
    .await;
    let now = match now {
        Ok(Some(row)) => CardNow {
            title: row.get("title"),
            status: row.get("status"),
            question: row.get("question"),
            ours: row.get::<Option<bool>, _>("ours").unwrap_or(false),
        },
        Ok(None) => return generic,
        Err(error) => {
            tracing::warn!(run = %run, "routines: could not read a run's card: {error}");
            return generic;
        }
    };
    let (ending, mv) = card_ending(generic, &turn, &now);
    if let Err(error) = apply(pool, run, card, &mv).await {
        tracing::warn!(run = %run, "routines: could not move a run's card: {}", error.1);
    }
    ending
}

/// A pickup run that did not start: its card goes back where it was, out of the
/// queue, with a progress note of why.
pub(super) async fn not_started(pool: &PgPool, run: Uuid, ending: &Ending) {
    let card: Result<Option<(Option<Uuid>, bool)>, _> =
        sqlx::query_as("SELECT card_id, card_from IS NOT NULL FROM routine_runs WHERE id = $1")
            .bind(run)
            .fetch_optional(pool)
            .await;
    let Ok(Some((Some(card), linked))) = card else {
        return;
    };
    let note = did_not_start(&ending.summary);
    let mv = if linked {
        CardMove::PutBack(note)
    } else {
        CardMove::Note(note)
    };
    if let Err(error) = apply(pool, run, card, &mv).await {
        tracing::warn!(run = %run, "routines: could not put back a run's card: {}", error.1);
    }
}

// ---------------------------------------------------------------------------------
// Routes.

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/projects/{id}/pickup", get(read).put(save))
        .route("/api/projects/{id}/cards/{card}/hand", post(hand))
        .route("/api/projects/{id}/cards/{card}/take-back", post(take_back))
        .with_state(state)
}

/// The person's pickup for the project, if they have one.
async fn mine(pool: &PgPool, owner: Uuid, project: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM routines WHERE owner_id = $1 AND project_id = $2 AND kind = 'board'",
    )
    .bind(owner)
    .bind(project)
    .fetch_optional(pool)
    .await
}

/// What the board shows of the person's pickup: whether routines run here at all,
/// and their routine for the board with its grants and runs, or null.
async fn state(s: &AppState, owner: Uuid, project: Uuid) -> Result<Json<Value>, ApiError> {
    if !available(s).await {
        return Ok(Json(json!({"available": false, "routine": null})));
    }
    let settings = settings(&s.store.pool).await?;
    let mut body = match mine(&s.store.pool, owner, project).await? {
        Some(id) => reply(s, owner, id).await?.0,
        None => json!({"routine": null, "grants": [], "runs": [], "more": false}),
    };
    body["available"] = json!(true);
    body["limits"] = limits(&settings);
    Ok(Json(body))
}

async fn read(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<Uuid>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, false).await?;
    board::visible(&s.store.pool, user.id, project).await?;
    state(&s, user.id, project).await
}

/// What a person saves for a board's pickup.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PickupInput {
    /// Standing instructions for the board's cards; may be empty.
    #[serde(default)]
    pub prompt: String,
    pub model: Option<String>,
    #[serde(default)]
    pub collection_ids: Vec<Uuid>,
    #[serde(default)]
    pub connections_off: Vec<Uuid>,
    #[serde(default)]
    pub workspace: bool,
    #[serde(default)]
    pub browser: bool,
    pub schedule: super::ScheduleInput,
    pub time_zone: String,
    pub minutes: Option<i32>,
    pub ends_on: Option<NaiveDate>,
    pub cards_per_slot: Option<i32>,
}

/// Makes the person's pickup for the board, on, or saves its settings.
async fn save(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(project): Path<Uuid>,
    Json(body): Json<PickupInput>,
) -> Result<Json<Value>, ApiError> {
    let (user, settings) = person(&s, &headers, true).await?;
    let pool = &s.store.pool;
    let name: String = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT p.name FROM projects p WHERE p.id = $2 AND {}",
        crate::projects::VISIBLE
    )))
    .bind(user.id)
    .bind(project)
    .fetch_optional(pool)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let cards = body.cards_per_slot.unwrap_or(DEFAULT_CARDS);
    if !(1..=MAX_CARDS).contains(&cards) {
        return Err(ApiError::bad("Take 1 to 5 cards each time"));
    }
    let input = super::RoutineInput {
        name: name_for(&name),
        prompt: body.prompt,
        model: body.model,
        project_id: Some(project),
        collection_ids: body.collection_ids,
        connections_off: body.connections_off,
        workspace: body.workspace,
        browser: body.browser,
        schedule: body.schedule,
        time_zone: body.time_zone,
        quiet: false,
        minutes: body.minutes,
        ends_on: body.ends_on,
    };
    let mut checked = super::check_for(&s, &user, &input, &settings, true).await?;
    checked.cards_per_slot = cards;
    match mine(pool, user.id, project).await? {
        Some(id) => super::update(pool, user.id, id, &checked).await?,
        None => {
            super::create(pool, user.id, &checked, &settings).await?;
        }
    }
    super::touch(pool, user.id).await;
    state(&s, user.id, project).await
}

/// "Hand to the assistant": the card waits for the person's pickup, and starts here
/// at once when there is room.
async fn hand(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, card)): Path<(Uuid, Uuid)>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (user, _) = person(&s, &headers, true).await?;
    let pool = &s.store.pool;
    board::visible(pool, user.id, project).await?;
    let found = board::card(pool, user.id, project, card).await?;
    if matches!(found.status.as_str(), "done" | "dismissed") {
        return Err(ApiError::conflict(
            "This card is done. Move it back to hand it over.",
        ));
    }
    // Another person's pickup run working it now is not taken over, between its
    // turns either.
    if found.pickup_running == Some(true) && found.worker_id != Some(user.id) {
        return Err(ApiError::conflict(format!(
            "{}’s assistant is working this card right now",
            found.worker_name.as_deref().unwrap_or("Someone")
        )));
    }
    if found.status == "doing" && found.chat_working {
        return Err(ApiError::conflict("A chat is working this card right now"));
    }
    let routine = mine(pool, user.id, project)
        .await?
        .ok_or_else(|| ApiError::conflict("Set up pickup for this board first"))?;
    let (status, paused): (String, Option<String>) =
        sqlx::query_as("SELECT status, paused_reason FROM routines WHERE id = $1")
            .bind(routine)
            .fetch_one(pool)
            .await?;
    stands(&status, paused.as_deref())?;
    if !queue_hand(pool, routine, card).await? {
        return Err(ApiError::conflict(
            "This card already waits for someone else's assistant",
        ));
    }
    super::touch(pool, user.id).await;
    start_queued(&s, routine).await;
    let card = board::card(pool, user.id, project, card).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"card": card.json()}))))
}

/// "Take back": the card no longer waits for the person's assistant.
async fn take_back(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((project, card)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, ApiError> {
    let user = s.auth.require(&headers, true).await?;
    let pool = &s.store.pool;
    board::visible(pool, user.id, project).await?;
    board::card(pool, user.id, project, card).await?;
    let done = sqlx::query(
        "UPDATE project_cards SET queued_for = NULL, queued_at = NULL, queued_hand = FALSE
         WHERE id = $1 AND project_id = $2 AND queued_for IN (SELECT id FROM routines WHERE owner_id = $3)",
    )
    .bind(card)
    .bind(project)
    .bind(user.id)
    .execute(pool)
    .await?;
    if done.rows_affected() == 0 {
        return Err(ApiError::conflict(
            "This card is not waiting for your assistant",
        ));
    }
    let card = board::card(pool, user.id, project, card).await?;
    Ok(Json(json!({"card": card.json()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(status: &str, ours: bool) -> CardNow {
        CardNow {
            title: "Plot the decode sweep".into(),
            status: status.into(),
            question: String::new(),
            ours,
        }
    }

    fn turn() -> Turn {
        Turn {
            minutes: 10,
            started: true,
            ..Turn::default()
        }
    }

    fn reported() -> Ending {
        Ending::new(Outcome::Reported, "Plotted it.")
    }

    #[test]
    fn a_name_is_made_from_the_project_and_keeps_to_its_limit() {
        assert_eq!(name_for(" Lantern  Keep "), "Board pickup: Lantern Keep");
        let long = name_for(&"x".repeat(200));
        assert_eq!(long.chars().count(), NAME_CHARS);
        assert!(long.ends_with('…'));
        let ninety =
            "Decode throughput under continuous batching on mixed GPU partitions (workshop paper)";
        assert!(name_for(ninety).chars().count() <= NAME_CHARS);
        assert!(name_for(ninety).ends_with("(workshop paper)"));
    }

    #[test]
    fn each_ending_leaves_the_card_in_a_column_that_says_how_it_went() {
        // Marked done: reported, naming the card.
        let (e, mv) = card_ending(reported(), &turn(), &card("done", true));
        assert_eq!(
            (e.outcome, e.summary.as_str(), mv),
            (
                Outcome::Reported,
                "Marked “Plot the decode sweep” done",
                CardMove::Leave
            )
        );
        // Asked a question with board_update: needs, with the question.
        let asking = CardNow {
            question: "Log or linear axis?".into(),
            ..card("waiting", true)
        };
        let (e, mv) = card_ending(reported(), &turn(), &asking);
        assert_eq!(
            (e.outcome, e.summary.as_str(), mv),
            (Outcome::Needs, "Log or linear axis?", CardMove::Leave)
        );
        // Ended in Now without marking it done: to Needs you.
        let (e, mv) = card_ending(reported(), &turn(), &card("doing", true));
        assert_eq!(e.outcome, Outcome::Needs);
        assert_eq!(
            e.summary,
            "Stopped without marking “Plot the decode sweep” done"
        );
        assert_eq!(
            mv,
            CardMove::Ask(
                "The assistant stopped without marking this card done. Its chat has what it did."
                    .into()
            )
        );
        // A step waiting for the person's say.
        let (e, mv) = card_ending(
            reported(),
            &Turn {
                waiting: Some("Lab cluster · submit_job".into()),
                ..turn()
            },
            &card("doing", true),
        );
        assert_eq!(
            (e.outcome, e.summary.as_str()),
            (Outcome::Needs, "Needs your say: Lab cluster · submit_job")
        );
        assert_eq!(
            mv,
            CardMove::Ask(
                "A step needs your say: Lab cluster · submit_job. Its chat has the details.".into()
            )
        );
        // The time limit.
        let stopped = Ending::new(Outcome::Stopped, "Stopped at the time limit (10 minutes)");
        let (e, mv) = card_ending(
            stopped,
            &Turn {
                timed_out: true,
                ..turn()
            },
            &card("doing", true),
        );
        assert_eq!(e.outcome, Outcome::Stopped);
        assert_eq!(
            mv,
            CardMove::Ask(
                "The assistant stopped at the 10-minute limit. Its chat has what it did.".into()
            )
        );
        // Failed: the reason, and the failure counts.
        let failed = Ending::new(Outcome::Failed, "The model is not available");
        let (e, mv) = card_ending(failed, &turn(), &card("doing", true));
        assert_eq!((e.outcome, e.counts), (Outcome::Failed, true));
        assert_eq!(
            mv,
            CardMove::Ask("The assistant's run failed: The model is not available".into())
        );
        // Skipped once its turn began (sign in again): back where it was.
        let skipped = Ending {
            counts: false,
            ..Ending::new(Outcome::Skipped, "You need to sign in")
        };
        let (e, mv) = card_ending(skipped.clone(), &turn(), &card("doing", true));
        assert_eq!(e.outcome, Outcome::Skipped);
        assert_eq!(
            mv,
            CardMove::PutBack("The assistant did not start. You need to sign in.".into())
        );
        // Never got a chat: a note where it is.
        let (_, mv) = card_ending(
            skipped,
            &Turn {
                started: false,
                ..turn()
            },
            &card("next", false),
        );
        assert_eq!(
            mv,
            CardMove::Note("The assistant did not start. You need to sign in.".into())
        );
        // A person took the card meanwhile: it stays with them.
        let (e, mv) = card_ending(reported(), &turn(), &card("doing", false));
        assert_eq!((e.outcome, mv), (Outcome::Reported, CardMove::Leave));
        assert_eq!(
            did_not_start("Chat was busy; it runs at the next time"),
            "The assistant did not start. Chat was busy."
        );
    }
}
