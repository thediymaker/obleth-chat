//! Routines' tests; those that need Postgres skip without TEST_DATABASE_URL. The runs
//! themselves, with a scripted gateway, are in tests/routines.rs.

use super::run::{self, ending, Ending, Outcome, Seen};
use super::schedule::{next_run, next_slot, spread, Kind, Schedule, SPREAD_SECS};
use super::*;
use crate::auth::grants::SIGN_IN_AGAIN;
use crate::lifecycle::TurnEnd;
use crate::test_support::Database;
use chrono::TimeZone;

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
}

fn time(h: u32, m: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, m, 0).unwrap()
}

fn daily(h: u32, m: u32) -> Schedule {
    Schedule {
        kind: Kind::Daily,
        at: time(h, m),
        weekday: None,
        every: None,
    }
}

async fn person(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, username, display_name, role, password_hash, last_active_at) VALUES ($1, $2, $2, 'user', 'x', NOW())")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// A daily routine at 08:00 in Berlin, on, whose next run is `next`.
async fn routine(pool: &PgPool, owner: Uuid, next: DateTime<Utc>) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO routines (id, owner_id, name, prompt, model, schedule, at_time, time_zone, ends_at, next_run_at)
         VALUES ($1, $2, 'Queue check', 'Check my queue', 'm', 'daily', '08:00', 'Europe/Berlin', NOW() + INTERVAL '30 days', $3)",
    )
    .bind(id)
    .bind(owner)
    .bind(next)
    .execute(pool)
    .await
    .unwrap();
    id
}

async fn status(pool: &PgPool, id: Uuid) -> (String, Option<String>, i32) {
    sqlx::query_as("SELECT status, paused_reason, failures FROM routines WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn settings_default() -> Settings {
    Settings {
        enabled: true,
        min_hours: 4,
        max_days: 90,
        idle_days: 14,
        per_person: 10,
        max_minutes: 30,
        at_once: 4,
    }
}

// ---------------------------------------------------------------------------------
// The schedule.

#[test]
fn a_schedule_names_its_times_and_days() {
    assert_eq!(daily(8, 0).slots(), [time(8, 0)]);
    assert_eq!(daily(8, 0).days(), [1, 2, 3, 4, 5, 6, 7]);
    let weekdays = Schedule {
        kind: Kind::Weekdays,
        ..daily(7, 30)
    };
    assert_eq!(weekdays.days(), [1, 2, 3, 4, 5]);
    let friday = Schedule {
        kind: Kind::Weekly,
        weekday: Some(5),
        ..daily(16, 0)
    };
    assert_eq!(friday.days(), [5]);
    // Every 6 hours from 14:15 runs at the same four times every day.
    let hours = Schedule {
        kind: Kind::Hours,
        every: Some(6),
        ..daily(14, 15)
    };
    assert_eq!(
        hours.slots(),
        [time(2, 15), time(8, 15), time(14, 15), time(20, 15)]
    );
    assert_eq!(hours.check(4), Ok(()));
    assert!(hours
        .check(8)
        .unwrap_err()
        .contains("at most every 8 hours"));
    let odd = Schedule {
        every: Some(5),
        ..hours.clone()
    };
    assert!(odd.check(1).is_err(), "5 does not divide a day");
    assert!(Schedule {
        kind: Kind::Weekly,
        ..daily(8, 0)
    }
    .check(4)
    .is_err());
    assert!(Schedule {
        weekday: Some(3),
        ..daily(8, 0)
    }
    .check(4)
    .is_err());
    assert!(
        daily(8, 0).check(24).is_ok(),
        "the shortest gap is for every N hours"
    );
}

#[test]
fn a_shortest_gap_no_hourly_choice_meets_offers_no_routines_every_few_hours() {
    assert!(super::schedule::hours_offered(12));
    assert!(!super::schedule::hours_offered(13));
    assert!(!super::schedule::hours_offered(24));
    for every in [Some(12), Some(24), None] {
        let hours = Schedule {
            kind: Kind::Hours,
            every,
            ..daily(8, 0)
        };
        assert_eq!(
            hours.check(24),
            Err(
                "Routines every few hours are not offered on this server. Choose another schedule."
                    .into()
            ),
            "{every:?}"
        );
    }
    assert!(Schedule {
        kind: Kind::Hours,
        every: Some(12),
        ..daily(8, 0)
    }
    .check(12)
    .is_ok());
}

#[test]
fn each_routine_starts_a_fixed_few_minutes_after_its_slot() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..200 {
        let id = Uuid::new_v4();
        let s = spread(id);
        assert_eq!(s, spread(id), "the same every time");
        assert!(s >= Duration::zero() && s < Duration::seconds(SPREAD_SECS));
        seen.insert(s.num_seconds());
    }
    assert!(seen.len() > 100, "spread out, not bunched: {}", seen.len());
}

#[tokio::test]
async fn the_next_slot_is_in_the_persons_zone_and_moves_with_the_clock() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let berlin = "Europe/Berlin";
    // 08:00 in Berlin is 07:00 UTC in winter.
    assert_eq!(
        next_slot(pool, &daily(8, 0), berlin, at(2026, 12, 7, 6, 0))
            .await
            .unwrap(),
        at(2026, 12, 7, 7, 0)
    );
    // Strictly after: at the slot itself, the next one is tomorrow's.
    assert_eq!(
        next_slot(pool, &daily(8, 0), berlin, at(2026, 12, 7, 7, 0))
            .await
            .unwrap(),
        at(2026, 12, 8, 7, 0)
    );
    // The clocks go forward on 29 March 2026: 08:00 is 07:00 UTC the day before and
    // 06:00 UTC that day.
    assert_eq!(
        next_slot(pool, &daily(8, 0), berlin, at(2026, 3, 28, 12, 0))
            .await
            .unwrap(),
        at(2026, 3, 29, 6, 0)
    );
    // 02:30 does not happen that day; the run is that day, once, at 03:30 summer time.
    let early = daily(2, 30);
    let skipped = next_slot(pool, &early, berlin, at(2026, 3, 28, 12, 0))
        .await
        .unwrap();
    assert_eq!(skipped, at(2026, 3, 29, 1, 30));
    assert_eq!(
        next_slot(pool, &early, berlin, skipped).await.unwrap(),
        at(2026, 3, 30, 0, 30),
        "and the day after, at 02:30 summer time"
    );
    // The clocks go back on 25 October 2026: 02:30 happens twice and runs once.
    let first = next_slot(pool, &early, berlin, at(2026, 10, 24, 12, 0))
        .await
        .unwrap();
    let next = next_slot(pool, &early, berlin, first).await.unwrap();
    assert!(
        first == at(2026, 10, 25, 0, 30) || first == at(2026, 10, 25, 1, 30),
        "{first}"
    );
    assert_eq!(next, at(2026, 10, 26, 1, 30), "not again an hour later");
    // A zone ahead of UTC: Monday 07:00 in Tokyo is Sunday 22:00 UTC.
    let weekdays = Schedule {
        kind: Kind::Weekdays,
        ..daily(7, 0)
    };
    assert_eq!(
        next_slot(pool, &weekdays, "Asia/Tokyo", at(2026, 12, 5, 0, 0))
            .await
            .unwrap(),
        at(2026, 12, 6, 22, 0)
    );
    // Weekdays skip the weekend: after Friday's run comes Monday's.
    let friday = at(2026, 12, 4, 13, 0);
    assert_eq!(
        next_slot(pool, &weekdays, "America/New_York", friday)
            .await
            .unwrap(),
        at(2026, 12, 7, 12, 0)
    );
    // Weekly on Wednesday (3) at 16:00 in New York, from a Thursday.
    let wednesday = Schedule {
        kind: Kind::Weekly,
        weekday: Some(3),
        ..daily(16, 0)
    };
    assert_eq!(
        next_slot(pool, &wednesday, "America/New_York", at(2026, 12, 3, 12, 0))
            .await
            .unwrap(),
        at(2026, 12, 9, 21, 0)
    );
    // Every 6 hours from 02:15 in UTC.
    let hours = Schedule {
        kind: Kind::Hours,
        every: Some(6),
        ..daily(2, 15)
    };
    assert_eq!(
        next_slot(pool, &hours, "UTC", at(2026, 12, 7, 9, 0))
            .await
            .unwrap(),
        at(2026, 12, 7, 14, 15)
    );
    assert_eq!(
        next_slot(pool, &hours, "UTC", at(2026, 12, 7, 21, 0))
            .await
            .unwrap(),
        at(2026, 12, 8, 2, 15)
    );
    // A run starts its spread after the slot, and the next run is the next day's.
    let id = Uuid::new_v4();
    let run = next_run(pool, &daily(8, 0), berlin, id, at(2026, 12, 7, 6, 0))
        .await
        .unwrap();
    assert_eq!(run, at(2026, 12, 7, 7, 0) + spread(id));
    assert_eq!(
        next_run(pool, &daily(8, 0), berlin, id, run).await.unwrap(),
        at(2026, 12, 8, 7, 0) + spread(id)
    );
    // Moments after the slot but before its spread, today's run is still to come.
    assert_eq!(
        next_run(pool, &daily(8, 0), berlin, id, at(2026, 12, 7, 7, 0))
            .await
            .unwrap(),
        if spread(id) > Duration::zero() {
            at(2026, 12, 7, 7, 0) + spread(id)
        } else {
            at(2026, 12, 8, 7, 0)
        }
    );
    db.close().await;
}

// ---------------------------------------------------------------------------------
// Claiming.

#[tokio::test]
async fn a_routine_that_missed_runs_runs_once_and_moves_on() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    // Chat was down for three days.
    let id = routine(pool, ana, Utc::now() - Duration::days(3)).await;
    let runs = run::claim(pool, 10).await.unwrap();
    assert_eq!(runs.len(), 1);
    let next: DateTime<Utc> = sqlx::query_scalar("SELECT next_run_at FROM routines WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(
        next > Utc::now() && next < Utc::now() + Duration::days(1) + Duration::minutes(5),
        "{next}"
    );
    // Its slot is still in Berlin's 08:00.
    let local: String =
        sqlx::query_scalar("SELECT to_char($1 AT TIME ZONE 'Europe/Berlin', 'HH24:MI')")
            .bind(next - spread(id))
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(local, "08:00");
    assert!(
        run::claim(pool, 10).await.unwrap().is_empty(),
        "not due again"
    );
    let (count, deadline_ok): (i64, bool) = sqlx::query_as(
        "SELECT COUNT(*), BOOL_AND(deadline_at > started_at + INTERVAL '9 minutes') FROM routine_runs WHERE routine_id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((count, deadline_ok), (1, true));
    db.close().await;
}

#[tokio::test]
async fn two_replicas_claiming_at_once_start_each_run_once() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let mut due = vec![];
    for n in 0..8 {
        due.push(routine(pool, ana, Utc::now() - Duration::minutes(n)).await);
    }
    for _ in 0..5 {
        let (a, b) = tokio::join!(run::claim(pool, 10), run::claim(pool, 10));
        let (a, b) = (a.unwrap(), b.unwrap());
        if a.is_empty() && b.is_empty() {
            break;
        }
    }
    let per_routine: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT routine_id, COUNT(*) FROM routine_runs GROUP BY routine_id")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(per_routine.len(), 8);
    assert!(per_routine.iter().all(|(_, n)| *n == 1), "{per_routine:?}");
    // A claim takes no more than it is given room for.
    sqlx::query("UPDATE routine_runs SET status = 'reported', ended_at = NOW()")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE routines SET next_run_at = NOW() - INTERVAL '1 minute'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(run::claim(pool, 3).await.unwrap().len(), 3);
    db.close().await;
}

#[tokio::test]
async fn a_slot_that_comes_while_a_run_goes_is_passed_over() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let id = routine(pool, ana, Utc::now() - Duration::minutes(1)).await;
    sqlx::query("INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at, by_hand) VALUES ($1, $2, $3, NOW() + INTERVAL '10 minutes', TRUE)")
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(ana)
        .execute(pool)
        .await
        .unwrap();
    assert!(run::claim(pool, 10).await.unwrap().is_empty());
    let next: DateTime<Utc> = sqlx::query_scalar("SELECT next_run_at FROM routines WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(next > Utc::now());
    db.close().await;
}

// ---------------------------------------------------------------------------------
// The limits.

#[tokio::test]
async fn a_routine_past_its_end_date_ends_and_does_not_run() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let id = routine(pool, ana, Utc::now() - Duration::minutes(1)).await;
    sqlx::query("UPDATE routines SET ends_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        run::claim(pool, 10).await.unwrap().is_empty(),
        "past its end, it is not claimed"
    );
    run::tidy(pool, 14).await.unwrap();
    assert_eq!(status(pool, id).await, ("ended".into(), None, 0));
    // Renewing moves the end 30 days on and it runs again.
    renew(pool, ana, id, &settings_default()).await.unwrap();
    let r = one(pool, ana, id).await.unwrap();
    assert_eq!(r.status, "on");
    assert!(r.next_run_at.is_some_and(|at| at > Utc::now()));
    let days = (r.ends_at - Utc::now()).num_hours() as f64 / 24.0;
    assert!((29.0..=31.1).contains(&days), "{days}");
    // Renewing never brings the end closer, also when the longest allowed is shorter.
    let short = Settings {
        max_days: 7,
        ..settings_default()
    };
    let before = r.ends_at;
    renew(pool, ana, id, &short).await.unwrap();
    assert_eq!(one(pool, ana, id).await.unwrap().ends_at, before);
    // At most the longest an administrator allows.
    sqlx::query("UPDATE routines SET ends_at = NOW() + INTERVAL '1 day' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    renew(pool, ana, id, &short).await.unwrap();
    let r = one(pool, ana, id).await.unwrap();
    let days = (r.ends_at - Utc::now()).num_days();
    assert!((6..=8).contains(&days), "{days}");
    db.close().await;
}

#[tokio::test]
async fn a_routine_is_not_renewed_with_a_schedule_no_longer_offered() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let id = routine(pool, ana, Utc::now() + Duration::hours(1)).await;
    sqlx::query("UPDATE routines SET schedule = 'hours', every_hours = 4 WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    renew(pool, ana, id, &settings_default()).await.unwrap();
    // The administrator raises the shortest gap: the routine keeps its end date.
    let slower = Settings {
        min_hours: 8,
        ..settings_default()
    };
    let before: DateTime<Utc> = sqlx::query_scalar("SELECT ends_at FROM routines WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    let refused = renew(pool, ana, id, &slower).await.unwrap_err();
    assert!(refused.1.contains("more often than this server now allows"));
    let after: DateTime<Utc> = sqlx::query_scalar("SELECT ends_at FROM routines WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    db.close().await;
}

#[tokio::test]
async fn routines_pause_when_their_person_stops_using_chat() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let ben = person(pool, "ben").await;
    let gone = routine(pool, ana, Utc::now() + Duration::hours(1)).await;
    let kept = routine(pool, ben, Utc::now() + Duration::hours(1)).await;
    sqlx::query("UPDATE users SET last_active_at = NOW() - INTERVAL '15 days', last_sign_in_at = NOW() - INTERVAL '20 days' WHERE id = $1")
        .bind(ana)
        .execute(pool)
        .await
        .unwrap();
    // A sign-in counts as use too.
    sqlx::query("UPDATE users SET last_active_at = NOW() - INTERVAL '30 days', last_sign_in_at = NOW() - INTERVAL '2 days' WHERE id = $1")
        .bind(ben)
        .execute(pool)
        .await
        .unwrap();
    run::tidy(pool, 14).await.unwrap();
    assert_eq!(
        status(pool, gone).await,
        ("paused".into(), Some("idle".into()), 0)
    );
    assert_eq!(status(pool, kept).await.0, "on");
    // It stays paused until they resume it, when it runs at its next slot.
    run::tidy(pool, 14).await.unwrap();
    assert_eq!(status(pool, gone).await.0, "paused");
    touch(pool, ana).await;
    set_paused(pool, ana, gone, false).await.unwrap();
    assert_eq!(status(pool, gone).await, ("on".into(), None, 0));
    run::tidy(pool, 14).await.unwrap();
    assert_eq!(status(pool, gone).await.0, "on", "using Chat counts");
    db.close().await;
}

/// A run of the routine, claimed now.
async fn claimed(pool: &PgPool, routine: Uuid) -> Uuid {
    sqlx::query("UPDATE routines SET next_run_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(routine)
        .execute(pool)
        .await
        .unwrap();
    let runs = run::claim(pool, 10).await.unwrap();
    assert_eq!(runs.len(), 1);
    runs[0]
}

#[tokio::test]
async fn three_failed_runs_in_a_row_pause_a_routine_and_a_sign_in_skip_does_not_count() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let id = routine(pool, ana, Utc::now() + Duration::hours(1)).await;
    let failed = Ending {
        outcome: Outcome::Failed,
        summary: "The model is not available".into(),
        counts: true,
    };
    let skipped = ending(&Seen {
        status: "error",
        error: Some(SIGN_IN_AGAIN),
        ..Seen::default()
    });
    assert_eq!(skipped.outcome, Outcome::Skipped);
    assert_eq!(skipped.summary, "You need to sign in");
    assert!(!skipped.counts);
    let reported = ending(&Seen {
        status: "completed",
        content: "## Two jobs failed\nDetails…",
        ..Seen::default()
    });
    for (ending, expected) in [
        (&failed, ("on", None, 1)),
        (&failed, ("on", None, 2)),
        // A skipped run neither counts nor clears the count, and the routine carries on.
        (&skipped, ("on", None, 2)),
        (&reported, ("on", None, 0)),
        (&failed, ("on", None, 1)),
        (&failed, ("on", None, 2)),
        (&failed, ("paused", Some("failures"), 3)),
    ] {
        let run = claimed(pool, id).await;
        run::finish(pool, run, ending, None).await.unwrap();
        let (s, reason, failures) = status(pool, id).await;
        assert_eq!((s.as_str(), reason.as_deref(), failures), expected);
        if s == "paused" {
            break;
        }
    }
    let summaries: Vec<(String, String)> = sqlx::query_as(
        "SELECT status, summary FROM routine_runs WHERE routine_id = $1 ORDER BY started_at",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        summaries[2],
        ("skipped".into(), "You need to sign in".into())
    );
    assert_eq!(summaries[3], ("reported".into(), "Two jobs failed".into()));
    // A paused routine is not claimed.
    sqlx::query("UPDATE routines SET next_run_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    assert!(run::claim(pool, 10).await.unwrap().is_empty());
    db.close().await;
}

#[tokio::test]
async fn a_turned_off_account_s_routines_never_run() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    routine(pool, ana, Utc::now() - Duration::minutes(1)).await;
    sqlx::query("UPDATE users SET enabled = FALSE WHERE id = $1")
        .bind(ana)
        .execute(pool)
        .await
        .unwrap();
    assert!(run::claim(pool, 10).await.unwrap().is_empty());
    db.close().await;
}

#[test]
fn quiet_or_reported_comes_from_the_tool_call_not_the_text() {
    let base = Seen {
        status: "completed",
        content: "Nothing new today; no new papers matched.",
        minutes: 10,
        ..Seen::default()
    };
    // Text that says nothing happened is still a report without the call.
    assert_eq!(ending(&base).outcome, Outcome::Reported);
    let quiet = ending(&Seen {
        quiet: Some("No new papers since yesterday"),
        content: "## Three new papers\n…",
        ..base
    });
    assert_eq!(
        (quiet.outcome, quiet.summary.as_str()),
        (Outcome::Quiet, "No new papers since yesterday")
    );
    // A step left waiting for the person's say outweighs the rest.
    let step = run::waiting_step("Fixture · submit_job", None, None, false);
    let needs = ending(&Seen {
        waiting: Some(&step),
        quiet: Some("x"),
        timed_out: true,
        ..base
    });
    assert_eq!(
        (needs.outcome, needs.summary.as_str()),
        (Outcome::Needs, "Needs your say: Fixture · submit_job")
    );
    assert_eq!(
        ending(&Seen {
            asked: true,
            ..base
        })
        .outcome,
        Outcome::Needs
    );
    let stopped = ending(&Seen {
        status: "interrupted",
        error: Some(&TurnEnd::Stopped.message()),
        timed_out: true,
        ..base
    });
    assert_eq!(
        (stopped.outcome, stopped.summary.as_str(), stopped.counts),
        (
            Outcome::Stopped,
            "Stopped at the time limit (10 minutes)",
            false
        )
    );
    let failed = ending(&Seen {
        status: "error",
        error: Some("Gateway reported an error during generation"),
        ..base
    });
    assert_eq!((failed.outcome, failed.counts), (Outcome::Failed, true));
    let restarted = ending(&Seen {
        status: "interrupted",
        error: Some(&TurnEnd::ShuttingDown.message()),
        ..base
    });
    assert_eq!(
        (restarted.outcome, restarted.counts),
        (Outcome::Failed, false)
    );
    assert_eq!(
        run::first_line("<think>hm</think>\n\n**Done.** All 3 jobs ran."),
        "Done. All 3 jobs ran."
    );
    assert_eq!(run::first_line(""), "Finished");
}

#[test]
fn a_launch_refused_for_the_persons_own_allowance_says_so_and_load_says_busy() {
    use crate::error::code;
    let skipped = |error: ApiError| {
        let e = run::not_started(&error);
        assert_eq!((e.outcome, e.counts), (Outcome::Skipped, false), "{e:?}");
        e.summary
    };
    assert_eq!(
        skipped(ApiError::too_many(
            "Chat is at capacity. Try again shortly."
        )),
        "Chat was busy; it runs at the next time"
    );
    assert_eq!(
        skipped(
            ApiError::too_many(
                "Your daily token allowance cannot reserve this output budget. Lower Maximum output tokens or wait until 00:00 UTC."
            )
            .with_code(code::DAILY_ALLOWANCE)
        ),
        "Your daily token allowance cannot reserve this output budget; it runs at the next time"
    );
    assert_eq!(
        skipped(
            ApiError::too_many("Your account allows 12 responses at once. Stop or wait for a response before starting another.")
                .with_code(code::AT_ONCE)
        ),
        "You had as many responses going as your account allows; it runs at the next time"
    );
}

#[tokio::test]
async fn a_person_has_at_most_so_many_routines() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let settings = Settings {
        per_person: 2,
        ..settings_default()
    };
    let input = RoutineInput {
        name: "  Papers \n on X ".into(),
        prompt: "Look for new papers on X".into(),
        model: None,
        project_id: None,
        collection_ids: vec![],
        connections_off: vec![],
        workspace: false,
        browser: false,
        schedule: ScheduleInput {
            kind: "weekdays".into(),
            time: "08:00".into(),
            weekday: None,
            every_hours: None,
        },
        time_zone: "Europe/Berlin".into(),
        quiet: true,
        minutes: None,
        ends_on: None,
    };
    let (name, _, schedule, minutes) = check_text(&input, &settings).unwrap();
    assert_eq!((name.as_str(), minutes), ("Papers on X", 10));
    let checked = Checked {
        name,
        prompt: input.prompt.clone(),
        model: "m".into(),
        project: None,
        collections: vec![],
        connections_off: vec![],
        workspace: false,
        browser: false,
        schedule,
        zone: input.time_zone.clone(),
        quiet: true,
        minutes,
        ends_at: Utc::now() + Duration::days(30),
        board: false,
        cards_per_slot: 1,
    };
    create(pool, ana, &checked, &settings).await.unwrap();
    create(pool, ana, &checked, &settings).await.unwrap();
    let third = create(pool, ana, &checked, &settings).await.unwrap_err();
    assert_eq!(third.0, StatusCode::CONFLICT);
    assert!(third.1.contains("You have 2 routines"), "{}", third.1);
    // The longest time limit and the shortest gap are the administrator's.
    let long = RoutineInput {
        minutes: Some(45),
        ..input
    };
    assert!(check_text(&long, &settings)
        .unwrap_err()
        .1
        .contains("1 to 30 minutes"));
    let hourly = RoutineInput {
        minutes: None,
        schedule: ScheduleInput {
            kind: "hours".into(),
            time: "08:00".into(),
            weekday: None,
            every_hours: Some(2),
        },
        ..long
    };
    assert!(check_text(&hourly, &settings)
        .unwrap_err()
        .1
        .contains("every 4 hours"));
    db.close().await;
}

#[tokio::test]
async fn routines_are_off_as_installed_and_the_switch_stops_the_worker() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    assert!(!settings(pool).await.unwrap().enabled);
    let ana = person(pool, "ana").await;
    routine(pool, ana, Utc::now() - Duration::minutes(1)).await;
    let auth = crate::auth::Auth::new(pool.clone(), crate::auth::AuthConfig::default())
        .await
        .unwrap();
    let pem = rsa::pkcs8::EncodePrivateKey::to_pkcs8_pem(
        &rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).unwrap(),
        Default::default(),
    )
    .unwrap();
    // A gateway nobody answers on: a run that started would fail, not hang the test.
    let gateway = crate::gateway::Gateway::new(
        "http://127.0.0.1:9".parse().unwrap(),
        pem.as_bytes(),
        "http://chat".into(),
        "obleth".into(),
    )
    .unwrap();
    let state = AppState::new(auth, pool.clone(), Some(gateway), 4);
    assert!(
        run::tick(&state).await.unwrap().is_empty(),
        "off: nothing runs"
    );
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    // On, with room for one run at once on this replica.
    let input = AdminInput {
        enabled: true,
        min_hours: 4,
        max_days: 90,
        idle_days: 14,
        per_person: 10,
        max_minutes: 30,
        at_once: 1,
    };
    save_settings(pool, ana, &input).await.unwrap();
    routine(pool, ana, Utc::now() - Duration::minutes(1)).await;
    let started = run::tick(&state).await.unwrap();
    assert_eq!(started.len(), 1, "one place, so one of the two waits");
    // The other is claimed once the first has ended.
    for _ in 0..200 {
        if state.routines.count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(run::tick(&state).await.unwrap().len(), 1);
    for _ in 0..200 {
        if state.routines.count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let outcomes: Vec<String> =
        sqlx::query_scalar("SELECT status FROM routine_runs ORDER BY started_at")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(outcomes, ["failed", "failed"], "the gateway never answered");
    db.close().await;
}

// ---------------------------------------------------------------------------------
// A board's pickup.

/// A project of `owner`'s with a board pickup of theirs, due now, taking `cards` cards
/// each slot.
async fn board_pickup(pool: &PgPool, owner: Uuid, cards: i32) -> (Uuid, Uuid) {
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name) VALUES ($1, $2, 'Lantern Keep')")
        .bind(project)
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO routines (id, owner_id, name, prompt, model, project_id, schedule, at_time, time_zone, ends_at,
           next_run_at, kind, cards_per_slot)
         VALUES ($1, $2, 'Board pickup: Lantern Keep', '', 'm', $3, 'daily', '08:00', 'Europe/Berlin',
           NOW() + INTERVAL '30 days', NOW() - INTERVAL '1 minute', 'board', $4)",
    )
    .bind(id)
    .bind(owner)
    .bind(project)
    .bind(cards)
    .execute(pool)
    .await
    .unwrap();
    (project, id)
}

async fn new_card(pool: &PgPool, project: Uuid, actor: crate::board::Actor, title: &str) -> Uuid {
    crate::board::make(
        pool,
        project,
        actor,
        crate::board::NewCard {
            title: title.into(),
            status: Some("next".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

async fn queued(pool: &PgPool, routine: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT title FROM project_cards WHERE queued_for = $1 ORDER BY queued_at, position",
    )
    .bind(routine)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_pickup_slot_takes_only_cards_a_person_put_in_up_next_one_at_a_time() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let (project, id) = board_pickup(pool, ana, 2).await;
    use crate::board::Actor;
    // The assistant's card is on top of Up next; a person put the other two there.
    new_card(
        pool,
        project,
        Actor::assistant(ana),
        "Fetch the page it found",
    )
    .await;
    new_card(pool, project, Actor::person(ana), "Plot the sweep").await;
    new_card(pool, project, Actor::person(ana), "Write the caption").await;
    new_card(pool, project, Actor::person(ana), "Check the units").await;
    let next_by: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT title, next_by FROM project_cards ORDER BY position")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(next_by[0].1.as_deref(), Some("assistant"), "{next_by:?}");
    // The slot queues two cards a person put there, and starts no run itself.
    assert!(run::claim(pool, 10).await.unwrap().is_empty());
    assert_eq!(
        queued(pool, id).await,
        ["Plot the sweep", "Write the caption"]
    );
    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    // One card at a time: the first starts, the second waits for it.
    let started = pickup::claim_cards(pool, 4, 14, None).await.unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(queued(pool, id).await, ["Write the caption"]);
    let (card, by_hand): (Uuid, bool) =
        sqlx::query_as("SELECT card_id, by_hand FROM routine_runs WHERE id = $1")
            .bind(started[0])
            .fetch_one(pool)
            .await
            .unwrap();
    let title: String = sqlx::query_scalar("SELECT title FROM project_cards WHERE id = $1")
        .bind(card)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!((title.as_str(), by_hand), ("Plot the sweep", false));
    assert!(pickup::claim_cards(pool, 4, 14, None)
        .await
        .unwrap()
        .is_empty());
    run::finish(
        pool,
        started[0],
        &Ending {
            outcome: Outcome::Reported,
            summary: "Done".into(),
            counts: false,
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        pickup::claim_cards(pool, 4, 14, None).await.unwrap().len(),
        1
    );
    // A person moving the assistant's card out and back puts it in Up next themselves.
    let assistant_card: Uuid =
        sqlx::query_scalar("SELECT id FROM project_cards WHERE title = 'Fetch the page it found'")
            .fetch_one(pool)
            .await
            .unwrap();
    for status in ["idea", "next"] {
        crate::board::change(
            pool,
            project,
            assistant_card,
            Actor::person(ana),
            crate::board::Change {
                status: Some(status.into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let by: Option<String> = sqlx::query_scalar("SELECT next_by FROM project_cards WHERE id = $1")
        .bind(assistant_card)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(by.as_deref(), Some("person"));
    db.close().await;
}

#[tokio::test]
async fn a_pickup_slot_with_nothing_to_take_makes_no_run() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let (project, id) = board_pickup(pool, ana, 3).await;
    new_card(
        pool,
        project,
        crate::board::Actor::assistant(ana),
        "From a page",
    )
    .await;
    assert!(run::claim(pool, 10).await.unwrap().is_empty());
    assert!(queued(pool, id).await.is_empty());
    assert!(pickup::claim_cards(pool, 4, 14, None)
        .await
        .unwrap()
        .is_empty());
    let (runs, next): (i64, DateTime<Utc>) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM routine_runs), next_run_at FROM routines WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(runs, 0);
    assert!(next > Utc::now(), "it moved on to its next slot");
    // Cards of a routine that has ended, or is paused for failures, wait; one paused
    // by its person runs what was handed over.
    let card = new_card(pool, project, crate::board::Actor::person(ana), "Plot").await;
    sqlx::query("UPDATE project_cards SET queued_for = $1, queued_at = NOW(), queued_hand = TRUE WHERE id = $2")
        .bind(id)
        .bind(card)
        .execute(pool)
        .await
        .unwrap();
    for (status, reason, runs) in [
        ("paused", Some("failures"), 0),
        ("ended", None, 0),
        ("paused", Some("person"), 1),
    ] {
        sqlx::query("UPDATE routines SET status = $2, paused_reason = $3 WHERE id = $1")
            .bind(id)
            .bind(status)
            .bind(reason)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(
            pickup::claim_cards(pool, 4, 14, None).await.unwrap().len(),
            runs,
            "{status} {reason:?}"
        );
    }
    db.close().await;
}

#[tokio::test]
async fn a_card_does_not_wait_for_a_pickup_that_has_ended() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let (project, id) = board_pickup(pool, ana, 1).await;
    let card = new_card(pool, project, crate::board::Actor::person(ana), "Plot").await;
    sqlx::query("UPDATE project_cards SET queued_for = $1, queued_at = NOW(), queued_hand = TRUE WHERE id = $2")
        .bind(id)
        .bind(card)
        .execute(pool)
        .await
        .unwrap();
    run::tidy(pool, 14).await.unwrap();
    assert_eq!(
        queued(pool, id).await,
        vec!["Plot"],
        "it waits while the pickup goes"
    );
    sqlx::query("UPDATE routines SET ends_at = NOW() - INTERVAL '1 minute' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    run::tidy(pool, 14).await.unwrap();
    assert!(queued(pool, id).await.is_empty());
    db.close().await;
}

#[tokio::test]
async fn a_board_pickup_goes_with_its_project() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let (project, id) = board_pickup(pool, ana, 1).await;
    // A prompt routine in the same project stays, without it.
    let other = routine(pool, ana, Utc::now() + Duration::hours(1)).await;
    sqlx::query("UPDATE routines SET project_id = $2 WHERE id = $1")
        .bind(other)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    // A second pickup for the same board is refused.
    let twice = sqlx::query(
        "INSERT INTO routines (id, owner_id, name, prompt, model, project_id, schedule, at_time, time_zone, ends_at, kind)
         VALUES ($1, $2, 'x', '', 'm', $3, 'daily', '08:00', 'UTC', NOW() + INTERVAL '1 day', 'board')",
    )
    .bind(Uuid::new_v4())
    .bind(ana)
    .bind(project)
    .execute(pool)
    .await;
    assert!(twice.is_err());
    sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    let left: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id, project_id FROM routines ORDER BY created_at")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(left, [(other, None)]);
    let _ = id;
    db.close().await;
}

#[tokio::test]
async fn migration_105_says_who_put_each_card_in_up_next() {
    let Some(db) = Database::before(105).await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name) VALUES ($1, $2, 'Lantern Keep')")
        .bind(project)
        .bind(ana)
        .execute(pool)
        .await
        .unwrap();
    // The assistant made the first and a person moved it to Up next; the second has
    // no history left; the third is an idea.
    let mut ids = vec![];
    for (title, status, made_by) in [
        ("Moved by a person", "next", "assistant"),
        ("No history", "next", "assistant"),
        ("An idea", "idea", "person"),
    ] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO project_cards (id, project_id, title, status, made_by) VALUES ($1, $2, $3, $4, $5)")
            .bind(id)
            .bind(project)
            .bind(title)
            .bind(status)
            .bind(made_by)
            .execute(pool)
            .await
            .unwrap();
        ids.push(id);
    }
    sqlx::query(
        "INSERT INTO project_card_events (id, card_id, action, actor, from_status, to_status)
         VALUES ($1, $2, 'made', 'assistant', NULL, 'idea'), ($3, $2, 'moved', 'person', 'idea', 'next')",
    )
    .bind(Uuid::new_v4())
    .bind(ids[0])
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let by: Vec<Option<String>> =
        sqlx::query_scalar("SELECT next_by FROM project_cards WHERE id = ANY($1) ORDER BY title")
            .bind(&ids)
            .fetch_all(pool)
            .await
            .unwrap();
    // Ordered by title: An idea, Moved by a person, No history.
    assert_eq!(by, [None, Some("person".into()), Some("assistant".into())]);
    db.close().await;
}

#[tokio::test]
async fn a_pickup_run_that_never_started_puts_its_card_back() {
    let Some(db) = Database::new().await else {
        return;
    };
    let pool = &db.pool;
    let ana = person(pool, "ana").await;
    let (project, id) = board_pickup(pool, ana, 1).await;
    use crate::board::Actor;
    new_card(pool, project, Actor::person(ana), "First").await;
    let card = new_card(pool, project, Actor::person(ana), "Second").await;
    new_card(pool, project, Actor::person(ana), "Third").await;
    let chat = Uuid::new_v4();
    sqlx::query("INSERT INTO conversations (id, owner_id, title, model, project_id) VALUES ($1, $2, 'Second', 'm', $3)")
        .bind(chat)
        .bind(ana)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    // The run took the card as its turn was to start.
    let mut tx = pool.begin().await.unwrap();
    let was = crate::board::where_is(&mut tx, card)
        .await
        .unwrap()
        .unwrap();
    crate::board::change_in(
        &mut tx,
        project,
        card,
        Actor::assistant(ana),
        crate::board::Change {
            chat_id: Some(chat),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let run = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, conversation_id, card_id, card_from, deadline_at)
         VALUES ($1, $2, $3, $4, $5, $6, NOW() + INTERVAL '10 minutes')",
    )
    .bind(run)
    .bind(id)
    .bind(ana)
    .bind(chat)
    .bind(card)
    .bind(serde_json::to_value(&was).unwrap())
    .execute(pool)
    .await
    .unwrap();
    let skipped = Ending {
        counts: false,
        outcome: Outcome::Skipped,
        summary: "You need to sign in".into(),
    };
    pickup::not_started(pool, run, &skipped).await;
    let back: (String, i32, Option<String>, Option<Uuid>, String) = sqlx::query_as(
        "SELECT status, position, worker, chat_id, progress FROM project_cards WHERE id = $1",
    )
    .bind(card)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        back,
        (
            "next".into(),
            1,
            None,
            None,
            "The assistant did not start. You need to sign in.".into()
        )
    );
    let last: (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT action, actor, from_status, to_status FROM project_card_events WHERE card_id = $1
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(card)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        last,
        (
            "moved".into(),
            "assistant".into(),
            Some("doing".into()),
            Some("next".into())
        )
    );
    db.close().await;
}
