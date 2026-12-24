//! Runs of an app that last: started from the app's form page or its Try panel, they
//! carry on when the person leaves and when Chat restarts, for as long as a transfer
//! takes. A replica holds the run with a claim it keeps renewing, and saves what each
//! step gave; when the claim runs out, another replica takes the run up from the steps
//! it has finished. The step that was under way starts over, except a Globus transfer,
//! which is followed rather than started twice.
use super::{engine, App, Definition};
use crate::{
    auth::{Identity, Role},
    connections::globus::steps,
    error::ApiError,
    AppState,
};
use axum::http::StatusCode;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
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
static CARRIED: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(64));
/// How long a claim lasts, and how often it is renewed.
const CLAIM_SECONDS: i64 = 90;
const RENEW: Duration = Duration::from_secs(20);
/// With no renewal for this long, another replica may be about to take the run.
const LET_GO: Duration = Duration::from_secs(75);
/// How often a replica looks for runs nobody holds.
const SWEEP: Duration = Duration::from_secs(20);
/// A run taken up this often without ending is given up.
const TAKEN_UP: i32 = 200;

/// The trace of a run `r` from the lines its finished steps left.
pub(super) const KEPT_TRACE: &str = "COALESCE((SELECT jsonb_agg(s.entry ORDER BY s.seq) FROM app_run_steps s WHERE s.run_id = r.id AND s.entry IS NOT NULL), '[]'::jsonb)";

/// What a run that lasts keeps, by the place of each step in it.
pub struct Hold {
    pub run: Uuid,
    claim: Uuid,
    pool: PgPool,
    outputs: Mutex<HashMap<String, Value>>,
    /// The places whose line the trace already has.
    noted: HashSet<String>,
}
impl Hold {
    pub fn noted(&self, place: &str) -> bool {
        self.noted.contains(place)
    }

    /// What the step at this place gave before the run was taken up again.
    pub fn output(&self, place: &str) -> Option<Value> {
        self.outputs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(place)
            .cloned()
    }

    /// Keeps a finished step: its line in the trace, and what it gave when the steps
    /// after a restart are to read that rather than run it again.
    pub async fn finished(
        &self,
        place: &str,
        output: Option<&Value>,
        entry: Value,
    ) -> Result<(), String> {
        // JSON null is a result like any other, so it is wrapped.
        let output = output.map(|v| json!({"value": v}));
        let mut pause = Duration::from_millis(250);
        for tries in 0.. {
            let kept = sqlx::query(
                "INSERT INTO app_run_steps (run_id, place, output, entry)
                 SELECT id, $3, $4, NULLIF($5, 'null'::jsonb) FROM app_runs WHERE id = $1 AND claim = $2 AND status = 'running'
                 ON CONFLICT (run_id, place) DO NOTHING",
            )
            .bind(self.run)
            .bind(self.claim)
            .bind(place)
            .bind(&output)
            .bind(&entry)
            .execute(&self.pool)
            .await;
            match kept {
                Ok(_) => return Ok(()),
                Err(error) if tries >= 5 => {
                    tracing::warn!(run = %self.run, "could not keep an app run's step: {error}");
                    return Err("Chat could not save what this step gave".into());
                }
                Err(_) => {
                    tokio::time::sleep(pause).await;
                    pause *= 2;
                }
            }
        }
        Ok(())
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
            "UPDATE app_runs SET claim = $1, claimed_until = NOW() + make_interval(secs => $2), taken_up = taken_up + 1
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
    Ended(Result<Value, String>, Vec<Value>),
    /// It was stopped, deleted, or another replica has it.
    Lost,
    /// Chat is shutting down here.
    Closing,
}

async fn carry(state: AppState, taken: Taken, _slot: SemaphorePermit<'static>) {
    let Taken { run, claim } = taken;
    let pool = state.store.pool.clone();
    let left = match load(&state, run, claim).await {
        Ok(Ok(work)) => follow(&state, run, claim, work).await,
        Ok(Err(why)) => Left::Ended(Err(why), vec![]),
        // The claim runs out and the run is taken up again.
        Err(error) => {
            tracing::warn!(run = %run, "could not read an app run: {error}");
            return;
        }
    };
    match left {
        Left::Ended(result, trace) => {
            let mut pause = Duration::from_millis(500);
            for _ in 0..6 {
                match end(&pool, run, claim, &result, &trace).await {
                    Ok(()) => return,
                    Err(error) => {
                        tracing::warn!(run = %run, "could not save how an app run ended: {error}");
                        tokio::time::sleep(pause).await;
                        pause *= 2;
                    }
                }
            }
        }
        Left::Lost => {}
        // Another replica need not wait for the claim to run out.
        Left::Closing => {
            let _ = sqlx::query(
                "UPDATE app_runs SET claimed_until = NOW() WHERE id = $1 AND claim = $2 AND status = 'running'",
            )
            .bind(run)
            .bind(claim)
            .execute(&pool)
            .await;
        }
    }
}

async fn end(
    pool: &PgPool,
    run: Uuid,
    claim: Uuid,
    result: &Result<Value, String>,
    trace: &[Value],
) -> Result<(), sqlx::Error> {
    let (status, output, error) = match result {
        Ok(v) => ("completed", v.clone(), None),
        Err(e) => ("failed", Value::Null, Some(e)),
    };
    let mut tx = pool.begin().await?;
    let ended = sqlx::query(&format!(
        "UPDATE app_runs r SET status = $3, output = $4, error = $5, finished_at = NOW(), now = NULL, claim = NULL, claimed_until = NULL,
             trace = CASE WHEN $6 = '[]'::jsonb THEN {KEPT_TRACE} ELSE $6 END
         WHERE id = $1 AND claim = $2 AND status = 'running'"
    ))
    .bind(run)
    .bind(claim)
    .bind(status)
    .bind(output)
    .bind(error)
    .bind(Value::Array(trace.to_vec()))
    .execute(&mut *tx)
    .await?;
    if ended.rows_affected() == 1 {
        forget_steps(&mut tx, run).await?;
    }
    tx.commit().await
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
    outputs: HashMap<String, Value>,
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
    chrono::DateTime<chrono::Utc>,
);

/// What a run needs to go on, or why it cannot.
async fn load(
    state: &AppState,
    run: Uuid,
    claim: Uuid,
) -> Result<Result<Work, String>, sqlx::Error> {
    let pool = &state.store.pool;
    let (app, actor, inputs, definition, taken_up, started): Row = sqlx::query_as(
        "SELECT app_id, actor_id, inputs, definition, taken_up, started_at FROM app_runs WHERE id = $1 AND claim = $2",
    )
    .bind(run)
    .bind(claim)
    .fetch_one(pool)
    .await?;
    let user = match actor {
        Some(actor) => crate::background::identity_of(pool, actor).await?,
        None => None,
    };
    let Some(user) = user.filter(|u| u.role == Role::Admin) else {
        return Ok(Err(
            "The person who started this can no longer run apps".into()
        ));
    };
    if taken_up > TAKEN_UP {
        return Ok(Err("The run was interrupted too often".into()));
    }
    let Ok(definition) = serde_json::from_value(definition) else {
        return Ok(Err(
            "This version of Chat cannot read the run's steps".into()
        ));
    };
    let collections = sqlx::query_scalar(
        "SELECT c.collection_id FROM project_collections c JOIN apps a ON a.project_id = c.project_id WHERE a.id = $1",
    )
    .bind(&app)
    .fetch_all(pool)
    .await?;
    let kept: Vec<(String, Option<Value>, Option<Value>)> = sqlx::query_as(
        "SELECT place, output, entry FROM app_run_steps WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(pool)
    .await?;
    let mut outputs = HashMap::new();
    let mut noted = HashSet::new();
    let mut trace = vec![];
    for (place, output, entry) in kept {
        if entry.is_some() {
            noted.insert(place.clone());
        }
        if let Some(value) = output.and_then(|o| o.get("value").cloned()) {
            outputs.insert(place, value);
        }
        trace.extend(entry);
    }
    let ends = started + chrono::Duration::days(LONGEST_DAYS);
    Ok(Ok(Work {
        definition,
        inputs,
        user,
        collections,
        outputs,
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
            hold: Some(Hold {
                run,
                claim,
                pool: steps_state.store.pool.clone(),
                outputs: Mutex::new(work.outputs),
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
            let held = sqlx::query(
                "UPDATE app_runs SET claimed_until = NOW() + make_interval(secs => $3) WHERE id = $1 AND claim = $2 AND status = 'running'",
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
        _ = renew => Left::Lost,
        _ = state.shutdown.cancelled() => Left::Closing,
    }
}

/// Stops a person's run and cancels the transfers it has under way. What it already
/// did stays done.
pub(super) async fn stop(
    state: &AppState,
    app: &str,
    run: Uuid,
    user: Uuid,
) -> Result<(), ApiError> {
    let pool = &state.store.pool;
    let mut tx = pool.begin().await?;
    let stopped: Option<Uuid> = sqlx::query_scalar(&format!(
        "UPDATE app_runs r SET status = 'failed', error = 'Stopped', finished_at = NOW(), now = NULL, claim = NULL, claimed_until = NULL,
             trace = {KEPT_TRACE}
         WHERE id = $1 AND app_id = $2 AND actor_id = $3 AND status = 'running' AND definition IS NOT NULL RETURNING id"
    ))
    .bind(run)
    .bind(app)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if stopped.is_none() {
        return Err(ApiError::conflict("This run has ended already"));
    }
    forget_steps(&mut tx, run).await?;
    tx.commit().await?;
    state.wakeups.send(pool, &wake_key(run)).await;
    let Some(connections) = &state.connections else {
        return Ok(());
    };
    if let Ok(mut globus) = steps::client(connections, user).await {
        let (cancelled, missed) = globus.cancel_run(run).await;
        if missed > 0 {
            tracing::warn!(run = %run, cancelled, missed, "could not cancel every transfer of a stopped app run");
            sqlx::query("UPDATE app_runs SET error = 'Stopped. A transfer it started could not be cancelled: see Globus' WHERE id = $1")
                .bind(run)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}
