//! Runs of an app that last: started from the app's form page or its Try panel, they
//! carry on when the person leaves and when Chat restarts, for as long as a transfer
//! takes. A replica holds the run with a claim it keeps renewing, and saves what each
//! step gave; when the claim runs out, another replica takes the run up from the steps
//! it has finished. The step that was under way starts over, except a Globus transfer,
//! which is followed rather than started twice. A run whose replicas keep dying under it
//! is ended rather than handed to the next one.
use super::{engine, room::Held, App, Definition};
use crate::{
    auth::{Identity, Role},
    connections::globus::{steps, Holder},
    error::ApiError,
    AppState,
};
use axum::http::StatusCode;
use serde_json::Value;
use sqlx::PgPool;
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// The longest a run goes on.
const LONGEST_DAYS: i64 = 7;
/// Runs one person may have going at once, over every app.
const EACH_PERSON: i64 = 5;
/// Runs this replica carries at once. Most of a run is waiting.
const CARRY: usize = 64;
static CARRIED: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(CARRY));
/// How long a claim lasts, and how often it is renewed.
const CLAIM_SECONDS: i64 = 90;
const RENEW: Duration = Duration::from_secs(20);
/// With no renewal for this long, another replica may be about to take the run.
const LET_GO: Duration = Duration::from_secs(75);
/// How often a replica looks for runs nobody holds.
const SWEEP: Duration = Duration::from_secs(20);
/// A run whose holder went without a word this often, with no step finished in between,
/// is given up: what ended those replicas may well be the run.
const CRASHES: i32 = 3;

/// The trace of a run `r` from the lines its finished steps left: the first
/// engine::MAX_TRACE of them, as in the trace it ends with.
pub(super) const KEPT_TRACE: &str = "COALESCE((SELECT jsonb_agg(k.entry ORDER BY k.seq) FROM (SELECT s.entry, s.seq FROM app_run_steps s WHERE s.run_id = r.id AND s.entry IS NOT NULL ORDER BY s.seq LIMIT 1000) k), '[]'::jsonb)";
/// The trace of a run `r` without what its steps gave, under way or ended.
pub(super) const LINES: &str = "CASE WHEN r.status = 'running'
    THEN (SELECT jsonb_agg(k.entry - 'output' ORDER BY k.seq) FROM (SELECT s.entry, s.seq FROM app_run_steps s WHERE s.run_id = r.id AND s.entry IS NOT NULL ORDER BY s.seq LIMIT 1000) k)
    ELSE (SELECT jsonb_agg(t.entry - 'output' ORDER BY t.n) FROM jsonb_array_elements(r.trace) WITH ORDINALITY t(entry, n)) END";

/// A kept output as it is saved: wrapped, since JSON null is a result like any other.
#[derive(serde::Serialize)]
struct Kept<'a> {
    value: &'a Value,
}

/// What a run that lasts keeps, by the place of each step in it.
pub struct Hold {
    run: Uuid,
    claim: Uuid,
    pool: PgPool,
    /// The places that had an output when the run was taken up. Each is read when the
    /// run comes to it, so taking a run up does not take all of it into memory.
    kept: HashSet<String>,
    /// The places whose line the trace already has.
    noted: HashSet<String>,
}
impl Hold {
    pub fn holder(&self) -> Holder {
        Holder {
            run: self.run,
            claim: self.claim,
        }
    }

    pub fn noted(&self, place: &str) -> bool {
        self.noted.contains(place)
    }

    /// What the step at this place gave before the run was taken up again.
    pub async fn output(&self, place: &str) -> Result<Option<Value>, String> {
        if !self.kept.contains(place) {
            return Ok(None);
        }
        let kept: Option<Option<Value>> = self
            .patiently("read what a step gave before the restart", || {
                sqlx::query_scalar(
                    "SELECT output FROM app_run_steps WHERE run_id = $1 AND place = $2",
                )
                .bind(self.run)
                .bind(place)
                .fetch_optional(&self.pool)
            })
            .await?;
        Ok(kept.flatten().map(|mut kept| kept["value"].take()))
    }

    /// Keeps a finished step: its line in the trace, and what it gave when the steps
    /// after a restart are to read that rather than run it again. A step that is really
    /// new shows that the run gets on, so the replicas it lost before no longer count.
    pub async fn finished(
        &self,
        place: &str,
        output: Option<&Value>,
        entry: Option<&Value>,
    ) -> Result<(), String> {
        self.patiently("save what this step gave", || {
            sqlx::query(
                "WITH kept AS (
                     INSERT INTO app_run_steps (run_id, place, output, entry)
                     SELECT id, $3, $4, $5 FROM app_runs WHERE id = $1 AND claim = $2 AND status = 'running'
                     ON CONFLICT (run_id, place) DO NOTHING RETURNING run_id)
                 UPDATE app_runs SET crashes = 0 WHERE id = (SELECT run_id FROM kept) AND crashes > 0",
            )
            .bind(self.run)
            .bind(self.claim)
            .bind(place)
            .bind(output.map(|value| sqlx::types::Json(Kept { value })))
            .bind(entry)
            .execute(&self.pool)
        })
        .await
        .map(|_| ())
    }

    /// Keeps what an item of a loop came to, at a place such as "each[3]". What the
    /// steps inside it gave is let go: nothing reads it again.
    pub async fn item(&self, place: &str, value: &Value) -> Result<(), String> {
        // The places below it sort between "each[3]/" and "each[3]0": '0' follows '/'.
        self.patiently("save what this step gave", || {
            sqlx::query(
                "WITH item AS (
                     INSERT INTO app_run_steps (run_id, place, output)
                     SELECT id, $3, $4 FROM app_runs WHERE id = $1 AND claim = $2 AND status = 'running'
                     ON CONFLICT (run_id, place) DO NOTHING RETURNING run_id),
                 unlisted AS (
                     DELETE FROM app_run_steps s USING item
                     WHERE s.run_id = item.run_id AND s.place > $3 || '/' AND s.place < $3 || '0' AND s.entry IS NULL)
                 UPDATE app_run_steps s SET output = NULL FROM item
                 WHERE s.run_id = item.run_id AND s.place > $3 || '/' AND s.place < $3 || '0'
                   AND s.entry IS NOT NULL AND s.output IS NOT NULL",
            )
            .bind(self.run)
            .bind(self.claim)
            .bind(place)
            .bind(sqlx::types::Json(Kept { value }))
            .execute(&self.pool)
        })
        .await
        .map(|_| ())
    }

    /// Asks the database again for a few seconds before a step fails on it.
    async fn patiently<T, F>(&self, what: &str, ask: impl Fn() -> F + Send) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, sqlx::Error>> + Send,
    {
        let mut pause = Duration::from_millis(250);
        for _ in 0..5 {
            if let Ok(done) = ask().await {
                return Ok(done);
            }
            tokio::time::sleep(pause).await;
            pause *= 2;
        }
        ask().await.map_err(|error| {
            tracing::warn!(run = %self.run, "an app run could not {what}: {error}");
            format!("Chat could not {what}")
        })
    }

    /// Says what the run is on now. Only for the page, so a miss is let go.
    pub async fn on(&self, now: Value) {
        let _ = sqlx::query("UPDATE app_runs SET now = $3 WHERE id = $1 AND claim = $2")
            .bind(self.run)
            .bind(self.claim)
            .bind(now)
            .execute(&self.pool)
            .await;
    }
}

/// The wake a run's holder listens for: the person stopped it.
fn wake_key(run: Uuid) -> String {
    format!("app-run:{run}")
}

struct Taken {
    run: Uuid,
    claim: Uuid,
}

/// Starts a run that lasts and returns its id; the steps go on in the background.
pub(super) async fn begin(
    state: &AppState,
    app: &App,
    definition: &Definition,
    given: &Value,
    user: &Identity,
    trigger: &'static str,
) -> Result<Uuid, ApiError> {
    let inputs = engine::inputs(definition, given)
        .map_err(|e| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e))?;
    let slot = CARRIED
        .try_acquire()
        .map_err(|_| ApiError::too_many("Too many runs at once; try again shortly"))?;
    let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
    let definition = serde_json::to_value(definition).map_err(|_| ApiError::internal())?;
    // Two starts at once count each other: the person's starts go one at a time.
    let mut tx = state.store.pool.begin().await?;
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR UPDATE")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    let going: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM app_runs WHERE actor_id = $1 AND status = 'running' AND definition IS NOT NULL",
    )
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if going >= EACH_PERSON {
        return Err(ApiError::too_many(format!(
            "You have {going} runs going. Wait for one to end, or stop one"
        )));
    }
    sqlx::query(
        "INSERT INTO app_runs (id, app_id, version, trigger, actor_id, inputs, definition, claim, claimed_until)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW() + make_interval(secs => $9))",
    )
    .bind(run)
    .bind(&app.id)
    .bind(if trigger == "test" { 0 } else { app.version })
    .bind(trigger)
    .bind(user.id)
    .bind(&inputs)
    .bind(&definition)
    .bind(claim)
    .bind(CLAIM_SECONDS as f64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tokio::spawn(carry(state.clone(), Taken { run, claim }, slot));
    Ok(run)
}

/// Takes up runs whose holder went away, such as at a restart.
pub async fn worker(state: AppState, shutdown: CancellationToken) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(SWEEP) => {}
            _ = shutdown.cancelled() => return,
        }
        if let Err(error) = sweep(&state).await {
            tracing::warn!("could not look for app runs to take up: {error}");
        }
    }
}

/// One look for runs nobody holds. Returns how many this replica took up.
pub async fn sweep(state: &AppState) -> Result<usize, sqlx::Error> {
    let mut taken = 0;
    while let Ok(slot) = CARRIED.try_acquire() {
        let claim = Uuid::new_v4();
        let run: Option<Uuid> = sqlx::query_scalar(
            // A holder that let the run go took its claim off it; one that died did not.
            "UPDATE app_runs SET claim = $1, claimed_until = NOW() + make_interval(secs => $2), crashes = crashes + (claim IS NOT NULL)::int
             WHERE id = (SELECT id FROM app_runs
                         WHERE status = 'running' AND definition IS NOT NULL AND claimed_until < NOW()
                         ORDER BY claimed_until FOR UPDATE SKIP LOCKED LIMIT 1)
             RETURNING id",
        )
        .bind(claim)
        .bind(CLAIM_SECONDS as f64)
        .fetch_optional(&state.store.pool)
        .await?;
        let Some(run) = run else { break };
        tokio::spawn(carry(state.clone(), Taken { run, claim }, slot));
        taken += 1;
    }
    Ok(taken)
}

/// How a run left this replica.
enum Left {
    /// It ended, with its result and trace.
    Ended(Result<Arc<Held>, String>, Vec<Value>),
    /// It was stopped or deleted, its person may no longer run apps, another replica has
    /// it, or Chat is shutting down here.
    LetGo,
}

async fn carry(state: AppState, taken: Taken, _slot: SemaphorePermit<'static>) {
    let Taken { run, claim } = taken;
    let pool = state.store.pool.clone();
    let left = match load(&state, run, claim).await {
        Ok(Ok(work)) => follow(&state, run, claim, work).await,
        Ok(Err(why)) => Left::Ended(Err(why), vec![]),
        // The run is taken up again.
        Err(error) => {
            tracing::warn!(run = %run, "could not read an app run: {error}");
            Left::LetGo
        }
    };
    let (result, trace) = match left {
        Left::Ended(result, trace) => (result, trace),
        Left::LetGo => return let_go(&pool, run, claim).await,
    };
    let mut pause = Duration::from_millis(500);
    let mut ended = None;
    for _ in 0..6 {
        match end(&pool, run, claim, &result, &trace).await {
            Ok(actor) => {
                ended = actor;
                break;
            }
            Err(error) => {
                tracing::warn!(run = %run, "could not save how an app run ended: {error}");
                tokio::time::sleep(pause).await;
                pause *= 2;
            }
        }
    }
    // A run that failed in one place may still copy in another, as in a For each.
    if let (Err(_), Some(actor)) = (&result, ended) {
        if let Err(error) = cancel_transfers(&state, run, actor).await {
            tracing::warn!(run = %run, "could not cancel the transfers of an app run: {error}");
        }
    }
}

/// Takes the claim off a run, so another replica, or this one, need not wait for it to
/// run out. With no claim on it the run was let go, not lost in a crash; so this goes on
/// trying for a while when it is the database that went away.
async fn let_go(pool: &PgPool, run: Uuid, claim: Uuid) {
    for _ in 0..24 {
        let done = sqlx::query(
            "UPDATE app_runs SET claim = NULL, claimed_until = NOW() WHERE id = $1 AND claim = $2 AND status = 'running'",
        )
        .bind(run)
        .bind(claim)
        .execute(pool)
        .await;
        if done.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Waits until this replica, shutting down, has let go of the runs it carried, so none of
/// them counts as lost in a crash; `most` at the longest.
pub async fn handed_over(most: Duration) {
    let _ = tokio::time::timeout(most, async {
        while CARRIED.available_permits() < CARRY {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

/// Cancels what an ended run still has moving. When that may not have worked, the run
/// says so: files may still be on their way to the wrong place.
async fn cancel_transfers(state: &AppState, run: Uuid, actor: Uuid) -> Result<(), sqlx::Error> {
    let pool = &state.store.pool;
    let cancelled = steps::cancel_run(pool, state.connections.as_ref(), actor, run).await;
    if !matches!(cancelled, Ok(true)) {
        sqlx::query("UPDATE app_runs SET error = error || '. A transfer it started could not be cancelled: see Globus' WHERE id = $1")
            .bind(run)
            .execute(pool)
            .await?;
    }
    cancelled.map(|_| ())
}

/// Saves how a run ended and gives the person it ran for, or nothing when it was no
/// longer this holder's to end.
async fn end(
    pool: &PgPool,
    run: Uuid,
    claim: Uuid,
    result: &Result<Arc<Held>, String>,
    trace: &[Value],
) -> Result<Option<Uuid>, sqlx::Error> {
    let (status, output, error) = match result {
        Ok(held) => ("completed", &held.value, None),
        Err(e) => ("failed", &Value::Null, Some(e)),
    };
    let mut tx = pool.begin().await?;
    let ended: Option<Option<Uuid>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE app_runs r SET status = $3, output = $4, error = $5, finished_at = NOW(), now = NULL, claim = NULL, claimed_until = NULL,
             trace = CASE WHEN $6 = '[]'::jsonb THEN {KEPT_TRACE} ELSE $6 END
         WHERE id = $1 AND claim = $2 AND status = 'running' RETURNING actor_id"
    )))
    .bind(run)
    .bind(claim)
    .bind(status)
    .bind(output)
    .bind(error)
    .bind(sqlx::types::Json(trace))
    .fetch_optional(&mut *tx)
    .await?;
    if ended.is_some() {
        forget_steps(&mut tx, run).await?;
    }
    tx.commit().await?;
    Ok(ended.flatten())
}

async fn forget_steps(tx: &mut sqlx::PgConnection, run: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM app_run_steps WHERE run_id = $1")
        .bind(run)
        .execute(tx)
        .await
        .map(|_| ())
}

struct Work {
    definition: Definition,
    inputs: Value,
    user: Identity,
    collections: Vec<Uuid>,
    kept: HashSet<String>,
    noted: HashSet<String>,
    trace: Vec<Value>,
    left: Duration,
}

type Row = (
    String,
    Option<Uuid>,
    Value,
    Value,
    i32,
    Option<String>,
    chrono::DateTime<chrono::Utc>,
);

/// What a run needs to go on, or why it cannot.
async fn load(
    state: &AppState,
    run: Uuid,
    claim: Uuid,
) -> Result<Result<Work, String>, sqlx::Error> {
    let pool = &state.store.pool;
    let (app, actor, inputs, definition, crashes, on, started): Row = sqlx::query_as(
        "SELECT app_id, actor_id, inputs, definition, crashes, now->>'title', started_at FROM app_runs WHERE id = $1 AND claim = $2",
    )
    .bind(run)
    .bind(claim)
    .fetch_one(pool)
    .await?;
    let cannot = |why: &str| Ok(Err(why.to_owned()));
    let user = match actor {
        Some(actor) => crate::background::identity_of(pool, actor).await?,
        None => None,
    };
    let Some(user) = user.filter(|u| u.role == Role::Admin) else {
        return cannot("The person who started this can no longer run apps");
    };
    if crashes >= CRASHES {
        let last = on.map_or(String::new(), |on| format!(", last seen on “{on}”"));
        return cannot(&format!(
            "Chat stopped {CRASHES} times in a row during this run{last}, so it was not taken up again"
        ));
    }
    let Ok(definition) = serde_json::from_value(definition) else {
        return cannot("This version of Chat cannot read the run's steps");
    };
    let collections = sqlx::query_scalar(
        "SELECT c.collection_id FROM project_collections c JOIN apps a ON a.project_id = c.project_id WHERE a.id = $1",
    )
    .bind(&app)
    .fetch_all(pool)
    .await?;
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT place FROM app_run_steps WHERE run_id = $1 AND output IS NOT NULL",
    )
    .bind(run)
    .fetch_all(pool)
    .await?;
    let lines: Vec<(String, Value)> = sqlx::query_as(
        "SELECT place, entry FROM app_run_steps WHERE run_id = $1 AND entry IS NOT NULL ORDER BY seq LIMIT $2",
    )
    .bind(run)
    .bind(engine::MAX_TRACE as i64)
    .fetch_all(pool)
    .await?;
    let (noted, trace) = lines.into_iter().unzip();
    let ends = started + chrono::Duration::days(LONGEST_DAYS);
    Ok(Ok(Work {
        definition,
        inputs,
        user,
        collections,
        kept: kept.into_iter().collect(),
        noted,
        trace,
        left: (ends - chrono::Utc::now()).to_std().unwrap_or_default(),
    }))
}

/// Ends the steps of a run with the task that carries it.
struct Aborts(tokio::task::AbortHandle);
impl Drop for Aborts {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs the steps while renewing the claim.
async fn follow(state: &AppState, run: Uuid, claim: Uuid, work: Work) -> Left {
    let pool = state.store.pool.clone();
    let left = work.left;
    let steps_state = state.clone();
    let mut steps = tokio::spawn(async move {
        let engine = engine::Run {
            state: &steps_state,
            user: work.user,
            collections: work.collections,
            trace: Mutex::new(work.trace),
            taken: Default::default(),
            room: Default::default(),
            within: None,
            hold: Some(Hold {
                run,
                claim,
                pool: steps_state.store.pool.clone(),
                kept: work.kept,
                noted: work.noted,
            }),
        };
        let result =
            match tokio::time::timeout(left, engine.go(&work.definition, work.inputs)).await {
                Ok(result) => result,
                Err(_) => Err(format!("The run took longer than {LONGEST_DAYS} days")),
            };
        (result, engine.trace.into_inner().unwrap_or_default())
    });
    let _aborts = Aborts(steps.abort_handle());
    let renew = async {
        let mut renewed = Instant::now();
        loop {
            state.wakeups.wait(&wake_key(run), RENEW).await;
            // Only while the person may run apps: the run acts as them all along.
            let held = sqlx::query(
                "UPDATE app_runs SET claimed_until = NOW() + make_interval(secs => $3) WHERE id = $1 AND claim = $2 AND status = 'running'
                     AND EXISTS (SELECT 1 FROM users u WHERE u.id = actor_id AND u.enabled AND u.role = 'admin')",
            )
            .bind(run)
            .bind(claim)
            .bind(CLAIM_SECONDS as f64)
            .execute(&pool)
            .await;
            match held {
                Ok(done) if done.rows_affected() == 1 => renewed = Instant::now(),
                Ok(_) => return,
                Err(_) if renewed.elapsed() > LET_GO => return,
                Err(_) => {}
            }
        }
    };
    tokio::select! {
        done = &mut steps => match done {
            Ok((result, trace)) => Left::Ended(result, trace),
            Err(_) => Left::Ended(Err("The run stopped unexpectedly".into()), vec![]),
        },
        _ = renew => Left::LetGo,
        _ = state.shutdown.cancelled() => Left::LetGo,
    }
}

/// Stops a run and cancels the transfers it has under way, as the person it ran for.
/// What it already did stays done. `actor` limits it to that person's runs; the app's
/// owner stops any run of the app.
pub(super) async fn stop(
    state: &AppState,
    app: &str,
    run: Uuid,
    actor: Option<Uuid>,
) -> Result<(), ApiError> {
    let pool = &state.store.pool;
    let mut tx = pool.begin().await?;
    let stopped: Option<Option<Uuid>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "UPDATE app_runs r SET status = 'failed', error = $4, finished_at = NOW(), now = NULL, claim = NULL, claimed_until = NULL,
             trace = {KEPT_TRACE}
         WHERE id = $1 AND app_id = $2 AND ($3::uuid IS NULL OR actor_id = $3) AND status = 'running' AND definition IS NOT NULL RETURNING actor_id"
    )))
    .bind(run)
    .bind(app)
    .bind(actor)
    .bind(match actor {
        Some(_) => "Stopped",
        None => "Stopped by the app's owner",
    })
    .fetch_optional(&mut *tx)
    .await?;
    let Some(person) = stopped else {
        return Err(ApiError::conflict("This run has ended already"));
    };
    forget_steps(&mut tx, run).await?;
    tx.commit().await?;
    // A task of its own, since Globus may take longer than the caller stays.
    let state = state.clone();
    tokio::spawn(async move {
        let pool = &state.store.pool;
        state.wakeups.send(pool, &wake_key(run)).await;
        match person {
            Some(person) => cancel_transfers(&state, run, person).await,
            None => Ok(()),
        }
    })
    .await
    .map_err(|_| ApiError::internal())??;
    Ok(())
}

/// Stops the runs of a project's app before it is deleted. Their transfers go with them:
/// nothing would show them any more, nor stop them. A Globus that does not answer holds
/// the deletion up only so long.
pub async fn stop_all(state: &AppState, project: Uuid) -> Result<(), ApiError> {
    let going: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT r.app_id, r.id FROM app_runs r JOIN apps a ON a.id = r.app_id
         WHERE a.project_id = $1 AND r.status = 'running' AND r.definition IS NOT NULL",
    )
    .bind(project)
    .fetch_all(&state.store.pool)
    .await?;
    let stops = going.iter().map(|(app, run)| stop(state, app, *run, None));
    let _ = tokio::time::timeout(
        Duration::from_secs(20),
        futures_util::future::join_all(stops),
    )
    .await;
    Ok(())
}
