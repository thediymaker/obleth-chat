//! When a routine runs. A schedule names times of day in the person's time zone:
//! every day, on weekdays or on one day of the week at a time, or every N hours from
//! a time. Postgres turns those local times into instants, so a daylight-saving
//! change moves a run with the clock on the wall: "8:00" stays 8:00. Each routine
//! starts a fixed 0 to 5 minutes after its slot, by its id, so that everyone's 8:00
//! routines do not start in the same second.

use chrono::{DateTime, NaiveTime, Timelike, Utc};
use sqlx::PgExecutor;
use uuid::Uuid;

/// How long the spread after a slot may be.
pub const SPREAD_SECS: i64 = 5 * 60;
/// The gaps an "every N hours" routine may have: they divide a day, so its runs fall
/// at the same times every day.
pub const HOURS: [u32; 7] = [1, 2, 3, 4, 6, 8, 12];

/// Whether any gap of `HOURS` meets the administrator's shortest gap: when none does
/// (a shortest gap of 24 hours), routines every few hours are not offered.
pub fn hours_offered(min_hours: u32) -> bool {
    HOURS.iter().any(|h| *h >= min_hours)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Daily,
    Weekdays,
    Weekly,
    Hours,
}

impl Kind {
    pub fn parse(text: &str) -> Option<Kind> {
        Some(match text {
            "daily" => Kind::Daily,
            "weekdays" => Kind::Weekdays,
            "weekly" => Kind::Weekly,
            "hours" => Kind::Hours,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Daily => "daily",
            Kind::Weekdays => "weekdays",
            Kind::Weekly => "weekly",
            Kind::Hours => "hours",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Schedule {
    pub kind: Kind,
    /// The time of day; for Hours, the first of the day's times.
    pub at: NaiveTime,
    /// The ISO day of the week, 1 for Monday; Weekly only.
    pub weekday: Option<u32>,
    /// Hours between runs; Hours only.
    pub every: Option<u32>,
}

impl Schedule {
    /// A schedule as a person may save it, with times to the minute, or why not.
    pub fn check(&self, min_hours: u32) -> Result<(), String> {
        if self.at.second() != 0 || self.at.nanosecond() != 0 {
            return Err("Give the time as hours and minutes".into());
        }
        match (self.kind, self.weekday, self.every) {
            (Kind::Weekly, Some(day), None) if (1..=7).contains(&day) => Ok(()),
            (Kind::Weekly, ..) => Err("Choose the day of the week".into()),
            (Kind::Hours, ..) if !hours_offered(min_hours) => Err(
                "Routines every few hours are not offered on this server. Choose another schedule."
                    .into(),
            ),
            (Kind::Hours, None, Some(every)) if HOURS.contains(&every) => {
                if every < min_hours {
                    Err(format!("Routines here run at most every {min_hours} hours"))
                } else {
                    Ok(())
                }
            }
            (Kind::Hours, ..) => Err("Choose every 1, 2, 3, 4, 6, 8 or 12 hours".into()),
            (_, None, None) => Ok(()),
            _ => Err("Only a weekly routine has a day, and only an hourly one a gap".into()),
        }
    }

    /// The local times of day it runs, earliest first.
    pub fn slots(&self) -> Vec<NaiveTime> {
        match (self.kind, self.every) {
            (Kind::Hours, Some(every)) if every > 0 => {
                let mut times: Vec<NaiveTime> = (0..24 / every)
                    .map(|n| {
                        let hour = (self.at.hour() + n * every) % 24;
                        NaiveTime::from_hms_opt(hour, self.at.minute(), 0)
                            .expect("an hour of the day")
                    })
                    .collect();
                times.sort();
                times
            }
            _ => vec![self.at],
        }
    }

    /// The ISO days of the week it runs on.
    pub fn days(&self) -> Vec<i32> {
        match (self.kind, self.weekday) {
            (Kind::Weekdays, _) => (1..=5).collect(),
            (Kind::Weekly, Some(day)) => vec![day as i32],
            _ => (1..=7).collect(),
        }
    }
}

/// A routine's fixed start after each slot: 0 to just under 5 minutes, by its id.
pub fn spread(id: Uuid) -> chrono::Duration {
    chrono::Duration::seconds((id.as_u128() % SPREAD_SECS as u128) as i64)
}

/// The first slot of a schedule after `after`, in a zone Postgres knows. A local time
/// a clock change skips runs at the instant Postgres gives it (an hour later on the
/// wall); a day has each of its times once, also when the clock goes back.
pub async fn next_slot<'e>(
    db: impl PgExecutor<'e>,
    schedule: &Schedule,
    zone: &str,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, sqlx::Error> {
    // Days from the one before `after` in the zone, enough for a week's slot whatever
    // the zone's offset.
    let found: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT MIN(at) FROM (
             SELECT (d.day + s.slot) AT TIME ZONE $1 AS at
             FROM (SELECT ($2 AT TIME ZONE $1)::date + k AS day FROM generate_series(-1, 8) k) d
             CROSS JOIN unnest($3::time[]) AS s(slot)
             WHERE EXTRACT(ISODOW FROM d.day)::int = ANY($4)
         ) c WHERE c.at > $2",
    )
    .bind(zone)
    .bind(after)
    .bind(schedule.slots())
    .bind(schedule.days())
    .fetch_one(db)
    .await?;
    found.ok_or_else(|| sqlx::Error::Protocol("a schedule with no time in the next week".into()))
}

/// When a routine runs next after `after`: its next slot plus its spread.
pub async fn next_run<'e>(
    db: impl PgExecutor<'e>,
    schedule: &Schedule,
    zone: &str,
    id: Uuid,
    after: DateTime<Utc>,
) -> Result<DateTime<Utc>, sqlx::Error> {
    let spread = spread(id);
    Ok(next_slot(db, schedule, zone, after - spread).await? + spread)
}
