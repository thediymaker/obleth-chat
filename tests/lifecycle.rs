mod common;
use axum::http::StatusCode;
use common::Chats;
use obleth_chat::{
    lifecycle::{self, TurnEnd},
    store::Store,
};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

async fn owner(pool: &PgPool) -> Uuid {
    let owner = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users(id,username,display_name,role)VALUES($1,$2,'Lifecycle test','user')",
    )
    .bind(owner)
    .bind(format!("lifecycle-{owner}"))
    .execute(pool)
    .await
    .unwrap();
    owner
}

#[sqlx::test(migrations = "./migrations")]
async fn checkpoints_preserve_partial_output_and_index_only_when_terminal(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Checkpoint", "fixture").await.unwrap();
    let turn = store
        .start_turn(owner, chat.id, "Question", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        turn.generation_id,
        "partial searchable answer",
        Some("private thinking"),
        Some("request"),
    )
    .await
    .unwrap();
    let saved = store.get(owner, chat.id).await.unwrap();
    assert_eq!(saved.messages[1].status, "pending");
    assert_eq!(saved.messages[1].content, "partial searchable answer");
    assert_eq!(saved.messages[1].reasoning_content, "private thinking");
    // Reasoning that did not grow is left as saved.
    lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        turn.generation_id,
        "partial searchable answer, longer",
        None,
        Some("request"),
    )
    .await
    .unwrap();
    let saved = store.get(owner, chat.id).await.unwrap();
    assert_eq!(
        saved.messages[1].content,
        "partial searchable answer, longer"
    );
    assert_eq!(saved.messages[1].reasoning_content, "private thinking");
    let chunks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message_search_chunks WHERE message_id=$1")
            .bind(turn.assistant_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(chunks, 0);
    assert!(
        lifecycle::heartbeat(&pool, owner, chat.id, turn.generation_id)
            .await
            .unwrap()
            .is_none()
    );
    store
        .finish_turn_with_reasoning(
            owner,
            chat.id,
            turn.generation_id,
            "partial searchable answer",
            "private thinking",
            "interrupted",
            None,
            Some("request"),
        )
        .await
        .unwrap();
    let chunks: i64 =
        sqlx::query_scalar("SELECT count(*) FROM message_search_chunks WHERE message_id=$1")
            .bind(turn.assistant_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(chunks > 0);
    assert!(lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        turn.generation_id,
        "late overwrite",
        None,
        None
    )
    .await
    .is_err());
    assert_eq!(
        store.get(owner, chat.id).await.unwrap().messages[1].content,
        "partial searchable answer"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn abandoned_worker_cannot_renew_or_overwrite_replacement(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store
        .create(owner, "Lease fencing", "fixture")
        .await
        .unwrap();
    let old = store
        .start_turn(owner, chat.id, "First", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        old.generation_id,
        "saved before failure",
        None,
        None,
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE conversations SET generation_expires=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(chat.id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        lifecycle::heartbeat(&pool, owner, chat.id, old.generation_id)
            .await
            .unwrap()
            .is_some()
    );
    let recovered = store.get(owner, chat.id).await.unwrap();
    assert!(recovered.active_generation_id.is_none());
    assert_eq!(recovered.messages[1].status, "interrupted");
    assert_eq!(recovered.messages[1].content, "saved before failure");
    let next = store
        .start_turn(owner, chat.id, "Second", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    assert!(lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        old.generation_id,
        "old worker",
        None,
        None
    )
    .await
    .is_err());
    assert!(
        lifecycle::heartbeat(&pool, owner, chat.id, old.generation_id)
            .await
            .unwrap()
            .is_some()
    );
    lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        next.generation_id,
        "new worker",
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        store.get(owner, chat.id).await.unwrap().messages[3].content,
        "new worker"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn checkpoint_does_not_wait_for_a_long_user_transaction(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Busy owner", "fixture").await.unwrap();
    let turn = store
        .start_turn(owner, chat.id, "Question", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    // Stands in for an export, import or search holding the owner row.
    let mut busy = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(owner)
        .execute(&mut *busy)
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        lifecycle::checkpoint(
            &pool,
            owner,
            chat.id,
            turn.generation_id,
            "progress",
            None,
            None,
        ),
    )
    .await
    .expect("checkpoint waited for the user row")
    .unwrap();
    busy.rollback().await.unwrap();
    assert_eq!(
        store.get(owner, chat.id).await.unwrap().messages[1].content,
        "progress"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn checkpoint_lock_wait_is_a_transient_error(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Locked", "fixture").await.unwrap();
    let turn = store
        .start_turn(owner, chat.id, "Question", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    let mut busy = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM messages WHERE id=$1 FOR UPDATE")
        .bind(turn.assistant_id)
        .execute(&mut *busy)
        .await
        .unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        lifecycle::checkpoint(
            &pool,
            owner,
            chat.id,
            turn.generation_id,
            "progress",
            None,
            None,
        ),
    )
    .await
    .expect("checkpoint lock wait was not bounded")
    .unwrap_err();
    // Not CONFLICT: the worker retries on a later tick instead of aborting.
    assert_eq!(error.0, StatusCode::INTERNAL_SERVER_ERROR);
    busy.rollback().await.unwrap();
    lifecycle::checkpoint(
        &pool,
        owner,
        chat.id,
        turn.generation_id,
        "progress",
        None,
        None,
    )
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn check_reports_stop_and_expiry_without_renewing(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Check", "fixture").await.unwrap();
    let turn = store
        .start_turn(owner, chat.id, "Question", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    let expires = || {
        sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
            "SELECT generation_expires FROM conversations WHERE id=$1",
        )
        .bind(chat.id)
        .fetch_one(&pool)
    };
    let before = expires().await.unwrap();
    assert!(lifecycle::check(&pool, owner, chat.id, turn.generation_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(expires().await.unwrap(), before);
    assert_eq!(
        lifecycle::check(&pool, owner, chat.id, Uuid::new_v4())
            .await
            .unwrap(),
        Some(TurnEnd::Superseded)
    );
    sqlx::query("UPDATE users SET enabled=FALSE WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        lifecycle::check(&pool, owner, chat.id, turn.generation_id)
            .await
            .unwrap(),
        Some(TurnEnd::Superseded)
    );
    sqlx::query("UPDATE users SET enabled=TRUE WHERE id=$1")
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE conversations SET generation_cancel_requested=TRUE WHERE id=$1")
        .bind(chat.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        lifecycle::check(&pool, owner, chat.id, turn.generation_id)
            .await
            .unwrap(),
        Some(TurnEnd::Stopped)
    );
    sqlx::query(
        "UPDATE conversations SET generation_cancel_requested=FALSE,generation_expires=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(chat.id)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        lifecycle::check(&pool, owner, chat.id, turn.generation_id)
            .await
            .unwrap(),
        Some(TurnEnd::Superseded)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn lease_recovery_uses_the_active_index_and_renewals_avoid_indexes(pool: PgPool) {
    let indexed: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename='conversations' AND indexdef LIKE '%generation_expires%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(indexed.is_empty(), "{indexed:?}");
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan=off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN UPDATE conversations SET active_generation=NULL,generation_expires=NULL WHERE owner_id=$1 AND active_generation IS NOT NULL AND generation_expires<=clock_timestamp()",
    )
    .bind(Uuid::new_v4())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("conversations_active_owner_idx")),
        "{plan:?}"
    );
}

#[test]
fn long_responses_checkpoint_less_often() {
    let tick = Duration::from_millis(750);
    assert!(!lifecycle::checkpoint_due(
        100,
        100,
        Duration::from_secs(60)
    ));
    assert!(lifecycle::checkpoint_due(20_000, 19_999, tick));
    assert!(!lifecycle::checkpoint_due(100_000, 99_000, tick));
    assert!(lifecycle::checkpoint_due(
        100_000,
        99_000,
        Duration::from_secs(3)
    ));
    // Past 128 KiB only a quarter more text saves, however long it took.
    assert!(!lifecycle::checkpoint_due(
        200_000,
        190_000,
        Duration::from_secs(60)
    ));
    assert!(lifecycle::checkpoint_due(250_000, 200_000, tick));
}

#[test]
fn checkpoint_writes_stay_linear_in_the_reply_size() {
    // A slow reply: 1 KiB per 750 ms tick, so the time rule is always met.
    for total in [64 * 1024, 1024 * 1024, 8 * 1024 * 1024] {
        let (mut saved, mut written) = (0usize, 0usize);
        for size in (1024..=total).step_by(1024) {
            if lifecycle::checkpoint_due(size, saved, Duration::from_secs(3)) {
                written += size;
                saved = size;
            }
        }
        assert!(written <= 40 * total, "{total}: {written}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_turn_getting_ready_keeps_its_lease_until_it_is_let_go(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Slow start", "fixture").await.unwrap();
    let turn = store
        .start_turn(owner, chat.id, "Question", "fixture", "", 0.7, 128)
        .await
        .unwrap();
    let left = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, f64>(
                "SELECT EXTRACT(EPOCH FROM generation_expires - clock_timestamp())::float8 FROM conversations WHERE id=$1",
            )
            .bind(chat.id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let nearly_out = || {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE conversations SET generation_expires=clock_timestamp()+INTERVAL '3 seconds' WHERE id=$1")
                .bind(chat.id)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    // A long search or a copy into the workspace has used most of the lease.
    nearly_out().await;
    let keeper = lifecycle::keep_lease(
        pool.clone(),
        owner,
        chat.id,
        turn.generation_id,
        Duration::from_millis(100),
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(
        left().await > 30.0,
        "the lease is renewed while getting ready"
    );
    // Let go, as when the turn's own heartbeat takes over: nothing more is renewed.
    drop(keeper);
    nearly_out().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(left().await < 3.0);
    // A stopped turn is not kept alive, and the keeper ends by itself.
    let keeper = lifecycle::keep_lease(
        pool.clone(),
        owner,
        chat.id,
        turn.generation_id,
        Duration::from_millis(100),
    );
    sqlx::query("UPDATE conversations SET generation_cancel_requested=TRUE WHERE id=$1")
        .bind(chat.id)
        .execute(&pool)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(left().await < 3.0);
    assert!(keeper.is_finished());
}

/// A reply the person stopped stays stopped when its worker dies before it ends:
/// recovery records the Stop, so Auto mode leaves it alone.
#[sqlx::test(migrations = "./migrations")]
async fn recovery_keeps_a_stop_whose_worker_died(pool: PgPool) {
    let owner = owner(&pool).await;
    let store = Store::new(pool.clone());
    let stopped = store.create(owner, "Stopped", "fixture").await.unwrap();
    let lost = store.create(owner, "Lost", "fixture").await.unwrap();
    for chat in [stopped.id, lost.id] {
        store
            .start_turn(owner, chat, "Question", "fixture", "", 0.7, 128)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE conversations SET generation_cancel_requested=(id=$1),generation_expires=NOW()-INTERVAL '1 second' WHERE owner_id=$2")
        .bind(stopped.id)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    store.recover_expired(owner).await.unwrap();
    let reply = |chat: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, Option<String>)>(
                "SELECT status,error_message FROM messages WHERE conversation_id=$1 AND role='assistant'",
            )
            .bind(chat)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        reply(stopped.id).await,
        (
            TurnEnd::Stopped.status().to_owned(),
            Some(TurnEnd::Stopped.message().into_owned())
        )
    );
    let (status, error) = reply(lost.id).await;
    assert_eq!(status, "interrupted");
    assert!(
        error.unwrap().contains("generation lease expired"),
        "a reply nobody stopped is shown as interrupted"
    );
}
