//! How long one tool call, and a whole tool turn, may take.
//!
//! Each tool keeps its own limits. These sit a little above them, so they stop
//! only a call that hangs, and they never count time spent waiting for the person
//! to answer a question.

use std::future::Future;
use std::sync::Mutex;
use std::time::Duration;
use tokio::time::Instant;

/// The limits a turn's tools run under (AppState.tool_time; shorter only in tests).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Work that stays in Chat or the workspace: files, knowledge, the board, notes.
    pub quick: Duration,
    /// The web, the browser, connected servers and clusters.
    pub network: Duration,
    /// Added to the limit of a tool that sets its own.
    pub grace: Duration,
    /// A tool turn's working time.
    pub turn: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            quick: Duration::from_secs(2 * 60),
            network: Duration::from_secs(5 * 60),
            grace: Duration::from_secs(60),
            turn: Duration::from_secs(2 * 60 * 60),
        }
    }
}

impl Limits {
    /// The limit for a tool whose own limit is `own`.
    pub fn beyond(&self, own: Duration) -> Duration {
        own + self.grace
    }
}

/// Runs a tool call for at most `limit`. Past it the call is dropped, and `stopped`
/// makes the call's result from what the model is told.
pub async fn within<T>(
    limit: Duration,
    call: impl Future<Output = T>,
    stopped: impl FnOnce(String) -> T,
) -> T {
    match tokio::time::timeout(limit, call).await {
        Ok(done) => done,
        Err(_) => stopped(ran_past(limit)),
    }
}

/// What the model reads about a call that was stopped at its limit.
pub fn ran_past(limit: Duration) -> String {
    format!(
        "This call ran past its {} limit and was stopped. It may have done part of its work, so check before running it again.",
        length(limit)
    )
}

/// A limit as an adjective: "2-hour", "9-minute", "75-second".
pub fn length(limit: Duration) -> String {
    match limit.as_secs() {
        s if s >= 3600 && s % 3600 == 0 => format!("{}-hour", s / 3600),
        s if s >= 60 && s % 60 == 0 => format!("{}-minute", s / 60),
        s => format!("{s}-second"),
    }
}

/// A turn's working time: the time since it began, less the time it spent waiting
/// for the person.
pub struct WorkClock {
    began: Instant,
    waits: Mutex<Waits>,
}

#[derive(Default)]
struct Waits {
    done: Duration,
    since: Option<Instant>,
}

impl WorkClock {
    pub fn start() -> Self {
        Self {
            began: Instant::now(),
            waits: Mutex::default(),
        }
    }

    pub fn worked(&self) -> Duration {
        let now = Instant::now();
        let waits = self.waits.lock().unwrap();
        let waiting = waits.since.map_or(Duration::ZERO, |since| now - since);
        (now - self.began).saturating_sub(waits.done + waiting)
    }

    /// Runs a wait for the person, which the clock does not count.
    pub async fn waiting<T>(&self, wait: impl Future<Output = T>) -> T {
        let _waiting = Waiting::begin(self);
        wait.await
    }

    /// Ends once the turn has worked for `limit`.
    pub async fn spent(&self, limit: Duration) {
        loop {
            let left = limit.saturating_sub(self.worked());
            if left.is_zero() {
                return;
            }
            // While the person is asked, the time left stays the same: look again later.
            tokio::time::sleep(left.max(Duration::from_secs(1))).await;
        }
    }
}

/// A wait in progress; ended when dropped, so a wait cut short still counts as one.
struct Waiting<'a>(&'a WorkClock);

impl<'a> Waiting<'a> {
    fn begin(clock: &'a WorkClock) -> Self {
        clock.waits.lock().unwrap().since = Some(Instant::now());
        Self(clock)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut waits = self.0.waits.lock().unwrap();
        if let Some(since) = waits.since.take() {
            waits.done += since.elapsed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_call_past_its_limit_is_stopped_with_a_result() {
        let quick = within(Duration::from_secs(5), async { "done" }, |_| "stopped").await;
        assert_eq!(quick, "done");
        let hangs = within(
            Duration::from_secs(120),
            std::future::pending::<String>(),
            |message| message,
        )
        .await;
        assert!(hangs.contains("its 2-minute limit"), "{hangs}");
    }

    #[test]
    fn limits_read_as_the_largest_whole_unit() {
        assert_eq!(length(Duration::from_secs(7200)), "2-hour");
        assert_eq!(length(Duration::from_secs(540)), "9-minute");
        assert_eq!(length(Duration::from_secs(5400)), "90-minute");
        assert_eq!(length(Duration::from_secs(75)), "75-second");
    }

    #[tokio::test(start_paused = true)]
    async fn time_spent_waiting_for_the_person_is_not_work() {
        let clock = WorkClock::start();
        tokio::time::sleep(Duration::from_secs(30)).await;
        clock
            .waiting(tokio::time::sleep(Duration::from_secs(600)))
            .await;
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(clock.worked(), Duration::from_secs(40));
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_waits_out_a_question_and_ends_once_work_reaches_it() {
        let clock = WorkClock::start();
        let limit = Duration::from_secs(60);
        let asked = async {
            tokio::time::sleep(Duration::from_secs(50)).await;
            // Asked with 10 seconds of work left: the question takes 15 minutes.
            clock
                .waiting(tokio::time::sleep(Duration::from_secs(900)))
                .await;
            std::future::pending::<()>().await
        };
        let began = Instant::now();
        tokio::select! {
            _ = clock.spent(limit) => {}
            _ = asked => unreachable!(),
        }
        assert_eq!(clock.worked(), limit);
        assert_eq!(began.elapsed(), Duration::from_secs(960));
    }
}
