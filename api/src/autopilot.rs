//! Auto mode's watchdog. A chat in Auto mode runs unattended, often overnight, so
//! when its turn stops without finishing (the pod restarted, the gateway failed,
//! the model stalled or reached a size limit) or ends while research runs are
//! still going, Chat sends the model a short note to carry on. Nudges back off,
//! and stop after MAX_NUDGES in a row that made no progress, until the person
//! writes again.

use serde_json::Value;
use sqlx::Row;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::auth::grants::SIGN_IN_AGAIN;
use crate::background::identity_of;
use crate::error::code;
use crate::lifecycle::TurnEnd;
use crate::worker::{self, Start};
use crate::{launch_turn, models, AppState, Launch, PAUSED};

/// Nudges in a row before Chat leaves the chat for the person.
pub const MAX_NUDGES: i32 = 10;
/// A turn with at least this many steps made progress, so the count starts over.
const PROGRESS_STEPS: i32 = 10;
/// Only chats active this recently are nudged, so an old failure stays put.
const RECENT_HOURS: i32 = 12;

/// What the watchdog tells the model, and why.
#[derive(Debug, PartialEq)]
pub enum Nudge {
    /// The reply stopped before finishing, with the reason it stopped.
    Stopped(String),
    /// The turn paused at a limit.
    Paused,
    /// The reply finished while research runs were still going.
    RunsGoing,
}

impl Nudge {
    pub fn message(&self) -> String {
        match self {
            Nudge::Stopped(reason) => format!("[Auto mode] Your last reply stopped before finishing ({}). Continue where you left off: check the workspace and research_status first rather than redoing work.", reason.trim_end_matches('.')),
            Nudge::Paused => "[Auto mode] Continue where you left off.".into(),
            Nudge::RunsGoing => "[Auto mode] Research runs are still going. Wait for them with experiment_wait, then carry on with the research.".into(),
        }
    }
}

/// How a reply ends that Auto mode leaves alone until the person writes again: the
/// person's Stop, and a revoked token, which is meant to stop what it began.
fn final_ends() -> Vec<String> {
    [TurnEnd::Stopped, TurnEnd::Revoked]
        .iter()
        .map(|end| end.message().into_owned())
        .collect()
}

/// Decides whether a chat's last reply needs a nudge. A reply the person stopped
/// never does, nor one that stopped because they must sign in again. The
/// watchdog's query applies the same rules, so chats that need nothing never
/// fill its batch.
pub fn nudge_for(
    status: &str,
    error: Option<&str>,
    content: &str,
    runs_going: bool,
) -> Option<Nudge> {
    if error.is_some_and(|e| e.starts_with(SIGN_IN_AGAIN)) {
        return None;
    }
    match status {
        "interrupted" | "error" if !error.is_some_and(|e| final_ends().iter().any(|f| f == e)) => {
            Some(Nudge::Stopped(
                error.unwrap_or("it was interrupted").to_owned(),
            ))
        }
        "completed" if content.trim_end().ends_with(PAUSED) => Some(Nudge::Paused),
        "completed" if runs_going => Some(Nudge::RunsGoing),
        _ => None,
    }
}

pub async fn worker(s: AppState, shutdown: CancellationToken) {
    let pass = || async {
        if let Err(error) = tick(&s).await {
            tracing::warn!("auto mode watchdog: {error}");
        }
    };
    worker::every(worker::AUTO_MODE, Start::AfterPeriod, shutdown, pass).await
}

/// One pass of the watchdog; the worker runs it every minute.
pub async fn tick(s: &AppState) -> Result<(), sqlx::Error> {
    let Some(gateway) = s.gateway.clone() else {
        return Ok(());
    };
    if !s
        .connections
        .as_ref()
        .is_some_and(|c| c.auto_mode_allowed())
    {
        return Ok(());
    }
    // A worker that died leaves an expired lease, which is recovered here.
    let expired: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT owner_id FROM conversations WHERE auto_approve AND active_generation IS NOT NULL \
         AND generation_expires <= NOW() LIMIT 20",
    )
    .fetch_all(&s.store.pool)
    .await?;
    for owner in expired {
        let _ = s.store.recover_expired(owner).await;
    }
    // Each nudge waits longer after the chat last changed: 1, 2, 4, 8, 16, then 30 minutes.
    // Only chats that need a nudge are picked, so finished ones cannot crowd out
    // one that stopped.
    let rows = sqlx::query(
        "SELECT * FROM ( \
           SELECT c.id, c.owner_id, c.model, c.settings, c.auto_nudges, c.auto_nudged_at, c.updated_at, \
                  m.status, m.error_message, m.content, \
                  jsonb_array_length(COALESCE(m.activity, '[]'::jsonb)) AS steps, \
                  EXISTS(SELECT 1 FROM research r JOIN research_runs x ON x.research_id = r.id \
                         WHERE r.conversation_id = c.id AND x.status = 'running') AS runs_going \
           FROM conversations c \
           JOIN users u ON u.id = c.owner_id AND u.enabled \
           JOIN messages m ON m.id = c.selected_leaf_id AND m.role = 'assistant' \
           WHERE c.auto_approve AND c.active_generation IS NULL AND c.auto_nudges < $1 \
             AND c.updated_at > NOW() - make_interval(hours => $2) \
             AND GREATEST(c.updated_at, COALESCE(c.auto_nudged_at, c.updated_at)) \
                 < NOW() - make_interval(mins => LEAST(30, power(2, LEAST(c.auto_nudges, 5))::int)) \
         ) q \
         WHERE NOT starts_with(COALESCE(q.error_message, ''), $3) \
           AND CASE WHEN q.status IN ('interrupted', 'error') THEN NOT (COALESCE(q.error_message, '') = ANY($4)) \
                    WHEN q.status = 'completed' THEN q.runs_going \
                         OR right(rtrim(q.content, E' \\t\\r\\n'), length($5)) = $5 \
                    ELSE FALSE END \
         ORDER BY q.updated_at LIMIT 5",
    )
    .bind(MAX_NUDGES)
    .bind(RECENT_HOURS)
    .bind(SIGN_IN_AGAIN)
    .bind(final_ends())
    .bind(PAUSED)
    .fetch_all(&s.store.pool)
    .await?;
    for row in rows {
        if s.shutdown.is_cancelled() {
            break;
        }
        let id: Uuid = row.get("id");
        let status: String = row.get("status");
        let error: Option<String> = row.get("error_message");
        let content: String = row.get("content");
        let Some(nudge) = nudge_for(&status, error.as_deref(), &content, row.get("runs_going"))
        else {
            continue;
        };
        // A reply that did real work earns a fresh count.
        let steps: i32 = row.get("steps");
        let count = if steps >= PROGRESS_STEPS {
            1
        } else {
            row.get::<i32, _>("auto_nudges") + 1
        };
        // One replica claims each nudge.
        let claimed = sqlx::query(
            "UPDATE conversations SET auto_nudges = $2, auto_nudged_at = NOW() \
             WHERE id = $1 AND active_generation IS NULL AND auto_nudged_at IS NOT DISTINCT FROM $3",
        )
        .bind(id)
        .bind(count)
        .bind(row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("auto_nudged_at"))
        .execute(&s.store.pool)
        .await?
        .rows_affected()
            == 1;
        if !claimed {
            continue;
        }
        let owner: Uuid = row.get("owner_id");
        let Some(user) = identity_of(&s.store.pool, owner).await? else {
            continue;
        };
        let settings: Value = row.get("settings");
        let launch = Launch {
            content: nudge.message(),
            model: row.get("model"),
            attachment_ids: vec![],
            overrides: serde_json::from_value::<models::ParameterOverrides>(settings)
                .unwrap_or_default(),
            variant: None,
        };
        match launch_turn(
            s.clone(),
            gateway.clone(),
            user,
            crate::Started::Alone,
            id,
            launch,
        )
        .await
        {
            Ok(_) => {
                tracing::info!(conversation = %id, nudge = count, "auto mode nudged a stopped turn")
            }
            // Without a way to reach the models for this person, nudging again
            // would only fail again: the chat waits until they sign in and write.
            Err(error) if error.code() == Some(code::SIGN_IN_AGAIN) => {
                tracing::info!(conversation = %id, "auto mode stopped: its owner must sign in again");
                sqlx::query("UPDATE conversations SET auto_nudges = $2 WHERE id = $1")
                    .bind(id)
                    .bind(MAX_NUDGES)
                    .execute(&s.store.pool)
                    .await?;
            }
            Err(error) => {
                tracing::warn!(conversation = %id, "auto mode could not nudge: {}", error.1)
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nudges_only_what_stopped_without_the_person() {
        let ended = TurnEnd::SessionEnded;
        assert_eq!(
            nudge_for(ended.status(), Some(&ended.message()), "", false),
            Some(Nudge::Stopped(ended.message().into()))
        );
        assert_eq!(
            nudge_for(
                "error",
                Some("Gateway stream ended before completion"),
                "x",
                false
            ),
            Some(Nudge::Stopped(
                "Gateway stream ended before completion".into()
            ))
        );
        let stopped = TurnEnd::Stopped;
        assert_eq!(
            nudge_for(stopped.status(), Some(&stopped.message()), "", true),
            None,
            "the person pressed Stop"
        );
        let revoked = TurnEnd::Revoked;
        assert_eq!(
            nudge_for(revoked.status(), Some(&revoked.message()), "", true),
            None,
            "the token that started it was revoked"
        );
        assert_eq!(
            nudge_for(
                "completed",
                None,
                &format!(
                    "Done.\n\n_Paused because the model sent nothing for 10 minutes. {PAUSED}"
                ),
                false
            ),
            Some(Nudge::Paused)
        );
        assert_eq!(
            nudge_for("completed", None, "Started runs 4 and 5.", true),
            Some(Nudge::RunsGoing)
        );
        assert_eq!(nudge_for("completed", None, "All done.", false), None);
        assert_eq!(
            nudge_for("error", Some(SIGN_IN_AGAIN), "", true),
            None,
            "no one can reach the models for this chat until its owner signs in"
        );
        assert!(Nudge::Stopped("It broke.".into())
            .message()
            .contains("(It broke)"));
    }
}
