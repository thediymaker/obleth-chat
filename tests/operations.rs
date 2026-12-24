//! Real transaction tests against isolated SQLx databases. Usage comes only from
//! admitted Chat generations, never from client-authored/imported message usage.
mod common;
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use common::Chats;
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    operations,
    store::Store,
    AppState,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8085";
struct Session {
    id: Uuid,
    cookie: String,
    csrf: String,
}
async fn session(pool: &PgPool, role: &str) -> Session {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name,role)VALUES($1,$2,'Test user',$3)")
        .bind(id)
        .bind(format!("test_{}", id.simple()))
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    let token = URL_SAFE_NO_PAD.encode(Sha256::digest(id.as_bytes()));
    sqlx::query("INSERT INTO auth_sessions(token_hash,user_id,expires_at)VALUES($1,$2,NOW()+INTERVAL '1 hour')")
        .bind(Sha256::digest(token.as_bytes()).to_vec()).bind(id).execute(pool).await.unwrap();
    let csrf = URL_SAFE_NO_PAD.encode(Sha256::digest(
        format!("obleth-chat-csrf:{token}").as_bytes(),
    ));
    Session {
        id,
        cookie: format!("obleth_chat_session={token}"),
        csrf,
    }
}
async fn fixture(pool: &PgPool) -> Router {
    let auth = Auth::new(
        pool.clone(),
        AuthConfig {
            origin: ORIGIN.into(),
            session_hours: 12,
            bootstrap_username: None,
            bootstrap_password: None,
            oidc: None,
            login_rate_per_minute: 1000,
            ..AuthConfig::default()
        },
    )
    .await
    .unwrap();
    operations::router(AppState::new(auth, pool.clone(), None, 4))
}
async fn call(
    app: &Router,
    user: &Session,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let result = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("origin", ORIGIN)
                .header("cookie", &user.cookie)
                .header("x-csrf-token", &user.csrf)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = result.status();
    let bytes = result.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn set_limits(pool: &PgPool, limits: Value) {
    sqlx::query("UPDATE site_limits SET limits=$1 WHERE id=TRUE")
        .bind(limits)
        .execute(pool)
        .await
        .unwrap();
}
async fn ledger_count(pool: &PgPool, owner: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM generation_usage WHERE user_id=$1")
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn optional_follow_ups_are_visible_in_personal_usage_and_reservations(pool: PgPool) {
    let app = fixture(&pool).await;
    let user = session(&pool, "user").await;
    let generation = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(user.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    operations::reserve_follow_up_in(&mut tx, user.id, generation, "test-model", 256, 300)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let (status, active) = call(&app, &user, "GET", "/api/usage", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(active["today"]["requests"], 1);
    assert_eq!(active["today"]["activeGenerations"], 1);
    assert_eq!(active["today"]["reservedTokens"], 256);
    assert_eq!(active["today"]["incompleteUsage"], 0);
    assert!(active["quotaBasis"].as_str().unwrap().contains("follow-up"));
    let mut tx = pool.begin().await.unwrap();
    operations::finish_in(
        &mut tx,
        generation,
        Some(&json!({"prompt_tokens":90,"completion_tokens":25,"total_tokens":115})),
        "completed",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (_, finished) = call(&app, &user, "GET", "/api/usage", Value::Null).await;
    assert_eq!(finished["today"]["totalTokens"], 115);
    assert_eq!(finished["today"]["activeGenerations"], 0);
    assert_eq!(finished["today"]["reservedTokens"], 0);
    assert_eq!(finished["daily"][0]["totalTokens"], 115);
    // Usage is also broken down by the model that served it.
    assert_eq!(finished["byModel"][0]["model"], "test-model");
    assert_eq!(finished["byModel"][0]["totalTokens"], 115);
    assert_eq!(finished["byModel"][0]["requests"], 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn store_accounts_actual_generations_once_and_import_cannot_add_usage(pool: PgPool) {
    let app = fixture(&pool).await;
    let alice = session(&pool, "user").await;
    let bob = session(&pool, "user").await;
    let store = Store::new(pool.clone());
    let chat = store
        .create(alice.id, "Original", "test-model")
        .await
        .unwrap();
    let turn = store
        .start_turn(alice.id, chat.id, "Hello", "test-model", "", 0.7, 200)
        .await
        .unwrap();
    let (_, active) = call(&app, &alice, "GET", "/api/usage", Value::Null).await;
    assert_eq!(active["today"]["requests"], 1);
    assert_eq!(active["today"]["activeGenerations"], 1);
    assert_eq!(active["today"]["reservedTokens"], 200);
    assert_eq!(active["daily"][0]["reservedTokens"], 200);
    let usage = json!({"prompt_tokens":30,"completion_tokens":20,"total_tokens":50});
    store
        .finish_turn(
            alice.id,
            chat.id,
            turn.generation_id,
            "Hello back",
            "completed",
            Some(usage.clone()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .finish_turn(
                alice.id,
                chat.id,
                turn.generation_id,
                "Duplicate",
                "completed",
                Some(usage),
                None
            )
            .await
            .unwrap_err()
            .0,
        StatusCode::CONFLICT
    );
    let archive = store.export(alice.id, &[chat.id]).await.unwrap();
    store.import(bob.id, archive).await.unwrap();
    assert_eq!(ledger_count(&pool, bob.id).await, 0);
    let (_, bob_usage) = call(&app, &bob, "GET", "/api/usage", Value::Null).await;
    assert_eq!(bob_usage["totals"]["totalTokens"], 0);
    // UTC day boundaries apply to accepted request time, not conversation edits.
    sqlx::query("UPDATE generation_usage SET created_at=(date_trunc('day',NOW() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')-INTERVAL '1 hour' WHERE generation_id=$1").bind(turn.generation_id).execute(&pool).await.unwrap();
    let error = store
        .start_turn(alice.id, chat.id, "Again", "test-model", "", 0.7, 100)
        .await
        .unwrap();
    store
        .finish_turn(
            alice.id,
            chat.id,
            error.generation_id,
            "",
            "error",
            None,
            None,
        )
        .await
        .unwrap();
    let (status, report) = call(&app, &alice, "GET", "/api/usage", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["today"]["requests"], 1);
    assert_eq!(report["today"]["totalTokens"], 0);
    assert_eq!(report["totals"]["requests"], 2);
    assert_eq!(report["totals"]["totalTokens"], 50);
    assert_eq!(report["totals"]["errors"], 1);
    assert_eq!(report["totals"]["stopped"], 0);
    assert_eq!(report["totals"]["incompleteUsage"], 1);
    assert_eq!(report["totals"]["reservedTokens"], 0);
    assert_eq!(report["daily"].as_array().unwrap().len(), 2);
    store.delete(alice.id, chat.id).await.unwrap();
    assert_eq!(
        ledger_count(&pool, alice.id).await,
        2,
        "deleting a chat must not reset its quota"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn admission_is_atomic_across_concurrent_store_requests(pool: PgPool) {
    let owner = session(&pool, "user").await.id;
    let store = Store::new(pool.clone());
    set_limits(
        &pool,
        json!({"dailyRequests":2,"dailyTokens":null,"concurrentRequests":32}),
    )
    .await;
    let mut jobs = Vec::new();
    for i in 0..10 {
        let id = store
            .create(owner, &format!("Concurrent {i}"), "test-model")
            .await
            .unwrap()
            .id;
        let copy = Store::new(pool.clone());
        jobs.push(tokio::spawn(async move {
            (
                id,
                copy.start_turn(owner, id, "Hello", "test-model", "", 0.7, 100)
                    .await,
            )
        }));
    }
    let mut accepted = Vec::new();
    for job in jobs {
        let (id, result) = job.await.unwrap();
        match result {
            Ok(turn) => accepted.push((id, turn)),
            Err(error) => assert_eq!(error.0, StatusCode::TOO_MANY_REQUESTS),
        }
    }
    assert_eq!(accepted.len(), 2);
    assert_eq!(ledger_count(&pool, owner).await, 2);
    let messages:i64=sqlx::query_scalar("SELECT COUNT(*) FROM messages m JOIN conversations c ON c.id=m.conversation_id WHERE c.owner_id=$1").bind(owner).fetch_one(&pool).await.unwrap();
    assert_eq!(
        messages, 4,
        "denied admissions cannot leave messages behind"
    );
    for (id, turn) in accepted {
        store
            .interrupt_turn(owner, id, turn.generation_id, "")
            .await
            .unwrap();
    }
    let next = store.create(owner, "Later", "test-model").await.unwrap();
    assert_eq!(
        store
            .start_turn(owner, next.id, "Hello", "test-model", "", 0.7, 100)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // An explicit per-user override can inherit/reset daily limits and set concurrency.
    sqlx::query("INSERT INTO user_limit_overrides(user_id,limits)VALUES($1,$2)")
        .bind(owner)
        .bind(json!({"dailyRequests":null,"concurrentRequests":1}))
        .execute(&pool)
        .await
        .unwrap();
    store
        .start_turn(owner, next.id, "Hello", "test-model", "", 0.7, 100)
        .await
        .unwrap();
    let another = store
        .create(owner, "One at a time", "test-model")
        .await
        .unwrap();
    assert_eq!(
        store
            .start_turn(owner, another.id, "Hello", "test-model", "", 0.7, 100)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // The open turn's own worker agents are not a second response.
    let mut tx = pool.begin().await.unwrap();
    obleth_chat::operations::reserve_agent_in(
        &mut tx,
        owner,
        Uuid::new_v4(),
        "test-model",
        100,
        10,
        60,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn token_reservations_release_after_finish_and_expiry_without_inventing_usage(pool: PgPool) {
    let app = fixture(&pool).await;
    let user = session(&pool, "user").await;
    let store = Store::new(pool.clone());
    set_limits(&pool, json!({"dailyTokens":500,"concurrentRequests":3})).await;
    let first = store.create(user.id, "First", "test-model").await.unwrap();
    let second = store.create(user.id, "Second", "test-model").await.unwrap();
    let third = store.create(user.id, "Third", "test-model").await.unwrap();
    let a = store
        .start_turn(user.id, first.id, "One", "test-model", "", 0.7, 300)
        .await
        .unwrap();
    assert_eq!(
        store
            .start_turn(user.id, second.id, "Two", "test-model", "", 0.7, 300)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(ledger_count(&pool, user.id).await, 1);
    store
        .finish_turn(
            user.id,
            first.id,
            a.generation_id,
            "Done",
            "completed",
            Some(json!({"prompt_tokens":50,"completion_tokens":100,"total_tokens":150})),
            None,
        )
        .await
        .unwrap();
    let b = store
        .start_turn(user.id, second.id, "Two", "test-model", "", 0.7, 300)
        .await
        .unwrap();
    assert_eq!(
        store
            .start_turn(user.id, third.id, "Three", "test-model", "", 0.7, 100)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    sqlx::query(
        "UPDATE conversations SET generation_expires=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(second.id)
    .execute(&pool)
    .await
    .unwrap();
    let (_, expired) = call(&app, &user, "GET", "/api/usage", Value::Null).await;
    assert_eq!(
        expired["today"]["reservedTokens"], 0,
        "expired leases never retain reservations even before lazy recovery"
    );
    assert_eq!(expired["today"]["incompleteUsage"], 1);
    assert_eq!(
        (&expired["today"]["stopped"], &expired["today"]["errors"]),
        (&json!(1), &json!(0)),
        "a reply whose lease lapsed stopped, it did not fail"
    );
    let c = store
        .start_turn(user.id, third.id, "Three", "test-model", "", 0.7, 300)
        .await
        .unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM generation_usage WHERE generation_id=$1")
            .bind(b.generation_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "interrupted");
    store
        .finish_turn(
            user.id,
            third.id,
            c.generation_id,
            "Done without usage",
            "completed",
            None,
            None,
        )
        .await
        .unwrap();
    let (_, report) = call(&app, &user, "GET", "/api/usage", Value::Null).await;
    assert_eq!(report["today"]["requests"], 3);
    assert_eq!(report["today"]["totalTokens"], 150);
    assert_eq!(report["today"]["incompleteUsage"], 2);
    assert_eq!(report["today"]["reservedTokens"], 0);
    assert_eq!(report["today"]["stopped"], 1);
    assert_eq!(report["today"]["errors"], 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn unreported_usage_is_charged_an_estimate_for_admission_only(pool: PgPool) {
    let app = fixture(&pool).await;
    let user = session(&pool, "user").await;
    let store = Store::new(pool.clone());
    set_limits(&pool, json!({"dailyTokens":1000,"concurrentRequests":3})).await;
    let charged = |generation: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<i64>>(
                "SELECT charged_tokens FROM generation_usage WHERE generation_id=$1",
            )
            .bind(generation)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let chats = [
        store.create(user.id, "Stop", "test-model").await.unwrap(),
        store.create(user.id, "Error", "test-model").await.unwrap(),
        store.create(user.id, "Expire", "test-model").await.unwrap(),
        store.create(user.id, "Next", "test-model").await.unwrap(),
    ];
    // Stop keeps 400 output bytes: 1 context token plus 100 output tokens.
    let stopped = store
        .start_turn(user.id, chats[0].id, "abcd", "test-model", "", 0.7, 300)
        .await
        .unwrap();
    store
        .finish_turn(
            user.id,
            chats[0].id,
            stopped.generation_id,
            &"x".repeat(400),
            "interrupted",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(charged(stopped.generation_id).await, Some(101));
    // Output beyond the reservation is capped at the admitted budget.
    let failed = store
        .start_turn(user.id, chats[1].id, "abcd", "test-model", "", 0.7, 50)
        .await
        .unwrap();
    store
        .finish_turn(
            user.id,
            chats[1].id,
            failed.generation_id,
            &"x".repeat(4000),
            "error",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(charged(failed.generation_id).await, Some(51));
    // An abandoned lease is charged from its last checkpoint.
    let expired = store
        .start_turn(user.id, chats[2].id, "abcd", "test-model", "", 0.7, 200)
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET content=$2 WHERE generation_id=$1")
        .bind(expired.generation_id)
        .bind("y".repeat(80))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE conversations SET generation_expires=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(chats[2].id)
    .execute(&pool)
    .await
    .unwrap();
    // Follow-up output is never saved, so its whole reservation is charged.
    let follow_up = Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(user.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    operations::reserve_follow_up_in(&mut tx, user.id, follow_up, "test-model", 256, 300)
        .await
        .unwrap();
    operations::finish_in(&mut tx, follow_up, None, "error")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(charged(follow_up).await, Some(75 + 256));
    // Charged so far: 101 + 51 + (1 + 20) + 331 = 504 of 1000.
    assert_eq!(
        store
            .start_turn(user.id, chats[3].id, "abcd", "test-model", "", 0.7, 497)
            .await
            .unwrap_err()
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    let next = store
        .start_turn(user.id, chats[3].id, "abcd", "test-model", "", 0.7, 496)
        .await
        .unwrap();
    assert_eq!(charged(expired.generation_id).await, Some(21));
    store
        .finish_turn(
            user.id,
            chats[3].id,
            next.generation_id,
            "Reported",
            "completed",
            Some(json!({"prompt_tokens":5,"completion_tokens":2,"total_tokens":7})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(charged(next.generation_id).await, None);
    let (_, report) = call(&app, &user, "GET", "/api/usage", Value::Null).await;
    assert_eq!(report["today"]["requests"], 5);
    assert_eq!(
        report["today"]["totalTokens"], 7,
        "estimates never appear as reported usage"
    );
    assert_eq!(report["today"]["incompleteUsage"], 4);
    // The reply someone stopped and the abandoned one are not failures.
    assert_eq!(report["today"]["errors"], 2);
    assert_eq!(report["today"]["stopped"], 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn failure_after_admission_rolls_back_messages_and_ledger_together(pool: PgPool) {
    let owner = session(&pool, "user").await.id;
    let store = Store::new(pool.clone());
    let chat = store.create(owner, "Rollback", "test-model").await.unwrap();
    sqlx::query("CREATE FUNCTION reject_fixture_assistant() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.role='assistant' THEN RAISE EXCEPTION 'injected persistence failure'; END IF; RETURN NEW; END $$").execute(&pool).await.unwrap();
    sqlx::query("CREATE TRIGGER reject_fixture_assistant BEFORE INSERT ON messages FOR EACH ROW EXECUTE FUNCTION reject_fixture_assistant()").execute(&pool).await.unwrap();
    assert!(store
        .start_turn(owner, chat.id, "Hello", "test-model", "", 0.7, 100)
        .await
        .is_err());
    assert_eq!(ledger_count(&pool, owner).await, 0);
    assert!(store.get(owner, chat.id).await.unwrap().messages.is_empty());
}

#[sqlx::test(migrations = "./migrations")]
async fn administrator_limits_are_validated_audited_and_usage_is_private(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let alice = session(&pool, "user").await;
    let bob = session(&pool, "user").await;
    for path in ["/api/admin/usage", "/api/admin/limits", "/api/admin/health"] {
        assert_eq!(
            call(&app, &alice, "GET", path, Value::Null).await.0,
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &app,
            &alice,
            "PATCH",
            "/api/admin/limits",
            json!({"dailyRequests":5})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    for invalid in [
        json!({"dailyRequests":0}),
        json!({"dailyTokens":-1}),
        json!({"concurrentRequests":null}),
        json!({"concurrentRequests":33}),
        json!({"extra":1}),
    ] {
        assert_eq!(
            call(&app, &admin, "PATCH", "/api/admin/limits", invalid)
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let (status, saved) = call(
        &app,
        &admin,
        "PATCH",
        "/api/admin/limits",
        json!({"dailyRequests":10,"dailyTokens":1000,"concurrentRequests":4}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let path = format!("/api/admin/limits/{}", alice.id);
    assert_eq!(
        call(
            &app,
            &admin,
            "PUT",
            &path,
            json!({"dailyRequests":null,"dailyTokens":2000})
        )
        .await
        .0,
        StatusCode::OK
    );
    let inherited = operations::effective_limits(&pool, bob.id).await.unwrap();
    assert_eq!(inherited.daily_requests, Some(10));
    let overrides = operations::effective_limits(&pool, alice.id).await.unwrap();
    assert_eq!(overrides.daily_requests, None);
    assert_eq!(overrides.daily_tokens, Some(2000));
    assert_eq!(overrides.concurrent_requests, 4);
    let store = Store::new(pool.clone());
    let chat = store.create(alice.id, "Usage", "test-model").await.unwrap();
    let turn = store
        .start_turn(alice.id, chat.id, "Hello", "test-model", "", 0.7, 100)
        .await
        .unwrap();
    store
        .finish_turn(
            alice.id,
            chat.id,
            turn.generation_id,
            "Done",
            "completed",
            Some(json!({"prompt_tokens":10,"completion_tokens":20,"total_tokens":30})),
            None,
        )
        .await
        .unwrap();
    let (status, report) = call(&app, &admin, "GET", "/api/admin/usage", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{report}");
    let rows = report["users"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let alice_row = rows
        .iter()
        .find(|row| row["id"] == alice.id.to_string())
        .unwrap();
    assert_eq!(alice_row["totals"]["totalTokens"], 30);
    assert_eq!(alice_row["limits"]["dailyTokens"], 2000);
    let bob_row = rows
        .iter()
        .find(|row| row["id"] == bob.id.to_string())
        .unwrap();
    assert_eq!(bob_row["totals"]["requests"], 0);
    assert_eq!(
        call(&app, &admin, "DELETE", &path, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operations::effective_limits(&pool, alice.id)
            .await
            .unwrap()
            .daily_requests,
        Some(10)
    );
    let audit: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE action='limits.update'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(audit, 3);
    let (status, health) = call(&app, &admin, "GET", "/api/admin/health", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["database"]["ready"], true);
    assert_eq!(health["gateway"]["configured"], false);
    assert_eq!(health["about"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        health["about"]["repository"],
        "https://github.com/thediymaker/obleth-chat"
    );
    assert_eq!(
        health["about"]["migration"]["version"],
        health["about"]["buildMigration"]
    );
    assert!(!health.to_string().contains("postgresql://"));
}

/// One usage record: `days_ago` days before now, with its model and purpose.
#[allow(clippy::too_many_arguments)]
async fn used(
    pool: &PgPool,
    owner: Uuid,
    days_ago: i32,
    model: impl Into<Option<&str>>,
    purpose: &str,
    status: &str,
    tokens: Option<i64>,
) {
    sqlx::query(
        "INSERT INTO generation_usage(generation_id,user_id,status,reserved_output_tokens,context_bytes,
           prompt_tokens,completion_tokens,total_tokens,usage_complete,created_at,finished_at,purpose,model,reservation_expires)
         VALUES($1,$2,$3,100,0,$4/2,$4-$4/2,$4,$4 IS NOT NULL,NOW()-make_interval(days=>$5),NOW()-make_interval(days=>$5),$6,$7,
           CASE WHEN $6='chat' THEN NULL ELSE NOW()-INTERVAL '1 hour' END)",
    )
    .bind(Uuid::new_v4())
    .bind(owner)
    .bind(status)
    .bind(tokens)
    .bind(days_ago)
    .bind(purpose)
    .bind(model.into())
    .execute(pool)
    .await
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn administrators_see_usage_over_a_period_by_model_group_and_person(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let alice = session(&pool, "user").await;
    let bob = session(&pool, "user").await;
    let carol = session(&pool, "user").await;
    assert_eq!(
        call(
            &app,
            &alice,
            "GET",
            "/api/admin/usage/overview",
            Value::Null
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    set_limits(&pool, json!({"dailyTokens": 1000})).await;
    used(&pool, alice.id, 0, "a", "chat", "completed", Some(400)).await;
    used(&pool, alice.id, 0, "a", "chat", "completed", Some(500)).await;
    used(&pool, alice.id, 0, "a", "chat", "error", None).await;
    used(&pool, bob.id, 10, "b", "chat", "completed", Some(2000)).await;
    used(&pool, bob.id, 0, "a", "follow_up", "completed", Some(50)).await;
    used(&pool, carol.id, 40, "b", "chat", "completed", Some(70)).await;

    let (status, o) = call(
        &app,
        &admin,
        "GET",
        "/api/admin/usage/overview?days=28",
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{o}");
    assert_eq!(o["totals"]["requests"], 5);
    assert_eq!(o["totals"]["totalTokens"], 2950);
    assert_eq!(o["totals"]["errors"], 1);
    assert_eq!(o["totals"]["people"], 2);
    assert_eq!(o["previous"]["requests"], 1);
    assert_eq!(o["byModel"][0]["name"], "b");
    assert_eq!(o["byModel"][1]["totalTokens"], 950);
    assert_eq!(o["byPurpose"][0]["name"], "chat");
    assert_eq!(o["byPurpose"][1]["name"], "follow_up");
    let people = o["people"].as_array().unwrap();
    assert_eq!(people.len(), 2);
    assert_eq!(people[0]["id"], bob.id.to_string());
    assert_eq!(people[1]["today"]["totalTokens"], 900);
    assert_eq!(o["nearLimit"], 1);
    assert_eq!(o["atLimit"], 0);
    assert_eq!(o["limited"][0]["id"], alice.id.to_string());
    assert_eq!(o["mix"], json!({"enabled": false}));
    assert!(o["series"]
        .as_array()
        .unwrap()
        .iter()
        .all(|b| b["at"].as_str().unwrap().len() == 10));

    let (_, today) = call(
        &app,
        &admin,
        "GET",
        "/api/admin/usage/overview?days=1",
        Value::Null,
    )
    .await;
    assert_eq!(today["totals"]["requests"], 4);
    assert!(today["series"]
        .as_array()
        .unwrap()
        .iter()
        .all(|b| b["at"].as_str().unwrap().len() == 13));
    let (_, model) = call(
        &app,
        &admin,
        "GET",
        "/api/admin/usage/overview?days=28&model=b",
        Value::Null,
    )
    .await;
    assert_eq!(model["totals"]["requests"], 1);
    assert_eq!(model["people"].as_array().unwrap().len(), 1);
    // A model filter leaves who is near a limit alone.
    assert_eq!(model["nearLimit"], 1);

    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO user_groups(id,name) VALUES($1,'Lab')")
        .bind(group)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_group_members(group_id,user_id) VALUES($1,$2)")
        .bind(group)
        .bind(alice.id)
        .execute(&pool)
        .await
        .unwrap();
    let (_, lab) = call(
        &app,
        &admin,
        "GET",
        &format!("/api/admin/usage/overview?days=28&group={group}"),
        Value::Null,
    )
    .await;
    assert_eq!(lab["totals"]["requests"], 3);
    assert_eq!(lab["groups"][0]["name"], "Lab");
    let username: String = sqlx::query_scalar("SELECT username FROM users WHERE id=$1")
        .bind(bob.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (_, found) = call(
        &app,
        &admin,
        "GET",
        &format!("/api/admin/usage/overview?days=28&q={username}"),
        Value::Null,
    )
    .await;
    assert_eq!(found["people"].as_array().unwrap().len(), 1);
    assert_eq!(
        found["totals"]["requests"], 5,
        "a search narrows only the people"
    );

    for bad in ["?days=3", "?days=28&unknown=1"] {
        assert_eq!(
            call(
                &app,
                &admin,
                "GET",
                &format!("/api/admin/usage/overview{bad}"),
                Value::Null
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call(
            &app,
            &admin,
            "GET",
            &format!("/api/admin/usage/overview?group={}", Uuid::new_v4()),
            Value::Null
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}

/// The numbers of one part of a split added up.
fn sum(numbers: &Value) -> i64 {
    numbers
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_i64().unwrap())
        .sum()
}
/// The parts of a split by name, with `other` in place of the name of the folded rest.
fn names(split: &Value) -> Vec<String> {
    split
        .as_array()
        .unwrap()
        .iter()
        .map(|part| match (part["other"].as_i64(), &part["name"]) {
            (Some(n), Value::Null) => format!("other {n}"),
            (None, Value::Null) => "earlier".into(),
            (None, name) => name.as_str().unwrap().into(),
            both => panic!("a part with a name and a count: {both:?}"),
        })
        .collect()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_person_sees_their_own_usage_bucket_by_bucket(pool: PgPool) {
    let app = fixture(&pool).await;
    let alice = session(&pool, "user").await;
    let bob = session(&pool, "admin").await;
    set_limits(&pool, json!({"dailyTokens": 1000})).await;
    let owner = alice.id;
    used(&pool, owner, 0, "a", "chat", "completed", Some(400)).await;
    used(&pool, owner, 0, "a", "follow_up", "interrupted", None).await;
    // A lapsed follow-up that nothing has cleaned up yet.
    used(&pool, owner, 0, "a", "follow_up", "reserved", None).await;
    used(&pool, owner, 2, "b", "chat", "completed", Some(300)).await;
    used(&pool, owner, 2, "b", "chat", "error", None).await;
    used(&pool, owner, 3, None, "chat", "completed", Some(1000)).await;
    used(&pool, owner, 29, "c", "agent", "completed", Some(20)).await;
    used(&pool, owner, 40, "old", "chat", "completed", Some(5000)).await;
    used(&pool, bob.id, 0, "secret", "chat", "error", Some(9000)).await;

    let (status, o) = call(&app, &alice, "GET", "/api/usage/overview", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{o}");
    assert_eq!(
        (&o["days"], &o["step"], &o["timezone"]),
        (&json!(30), &json!("day"), &json!("UTC"))
    );
    assert!(o["start"].as_str().unwrap().contains("T00:00:00"));
    assert_eq!(o["totals"]["requests"], 7);
    assert_eq!(o["totals"]["totalTokens"], 1720);
    assert_eq!(o["totals"]["errors"], 1);
    assert_eq!(o["totals"]["stopped"], 2);
    assert_eq!(o["today"]["requests"], 3);
    assert_eq!(o["today"]["totalTokens"], 400);
    for kind in ["promptTokens", "completionTokens"] {
        assert_eq!(o["perBucket"][kind].as_array().unwrap().len(), 30);
        assert_eq!(json!(sum(&o["perBucket"][kind])), o["totals"][kind]);
    }
    assert_eq!(o["limits"]["dailyTokens"], 1000);
    assert!(!o.to_string().contains("secret"), "{o}");
    let models = o["byModel"].as_array().unwrap();
    assert_eq!(
        models.iter().map(|m| m["name"].clone()).collect::<Vec<_>>(),
        [Value::Null, json!("a"), json!("b"), json!("c")]
    );
    assert_eq!(models[1]["requests"], 3);
    assert_eq!(models[1]["stopped"], 2);
    let trend = models[2]["trend"].as_array().unwrap();
    assert_eq!((trend.len(), &trend[27]), (30, &json!(300)));
    assert_eq!(o["byPurpose"][0]["name"], "chat");
    assert_eq!(o["byPurpose"][0]["totalTokens"], 1700);
    assert_eq!(names(&o["splits"]["model"]), ["earlier", "a", "b", "c"]);
    assert_eq!(
        names(&o["splits"]["purpose"]),
        ["chat", "agent", "follow_up"]
    );
    let c = &o["splits"]["model"][3];
    assert_eq!(
        c["tokens"][0], 20,
        "the first bucket is the period's first day"
    );
    assert_eq!(sum(&o["splits"]["model"][2]["errors"]), 1);

    // More than five models: the smallest are folded into one.
    for (model, tokens) in [("d", 10), ("e", 9), ("f", 8)] {
        used(&pool, owner, 1, model, "chat", "completed", Some(tokens)).await;
    }
    let (_, week) = call(
        &app,
        &alice,
        "GET",
        "/api/usage/overview?days=7",
        Value::Null,
    )
    .await;
    assert_eq!(
        names(&week["splits"]["model"]),
        ["earlier", "a", "b", "d", "e", "other 1"]
    );
    assert_eq!(
        week["splits"]["model"][5]["tokens"],
        json!([0, 0, 0, 0, 0, 8, 0])
    );
    let whole: i64 = week["splits"]["model"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| sum(&part["tokens"]))
        .sum();
    assert_eq!(whole, week["totals"]["totalTokens"].as_i64().unwrap());

    let (_, day) = call(
        &app,
        &alice,
        "GET",
        "/api/usage/overview?days=1",
        Value::Null,
    )
    .await;
    assert_eq!(day["step"], "hour");
    assert_eq!(day["totals"], day["today"]);
    assert_eq!(
        day["today"], week["today"],
        "today is today in every period"
    );
    let part = &day["splits"]["model"][0];
    assert_eq!(part["requests"].as_array().unwrap().len(), 24);
    assert_eq!(sum(&part["requests"]), 3);

    // Someone without any usage gets the same shape, empty.
    let carol = session(&pool, "user").await;
    let (status, none) = call(&app, &carol, "GET", "/api/usage/overview", Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(none["totals"]["requests"], 0);
    assert_eq!(none["splits"], json!({"model": [], "purpose": []}));
    assert_eq!(none["hours"], json!([]));

    let nobody = Session {
        id: Uuid::new_v4(),
        cookie: "obleth_chat_session=none".into(),
        csrf: String::new(),
    };
    assert_eq!(
        call(&app, &nobody, "GET", "/api/usage/overview", Value::Null)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn hours_of_the_week_follow_the_persons_time_zone(pool: PgPool) {
    let app = fixture(&pool).await;
    let alice = session(&pool, "user").await;
    used(&pool, alice.id, 1, "a", "chat", "completed", Some(1)).await;
    used(&pool, alice.id, 1, "a", "chat", "completed", Some(1)).await;
    // Both at 23:30 UTC on the same day, 05:00 the next day in Kolkata.
    let (utc, next): (i32, i32) = sqlx::query_as(
        "WITH t AS (SELECT date_trunc('day',NOW() AT TIME ZONE 'UTC')-INTERVAL '30 minutes' AS at),
           u AS (UPDATE generation_usage SET created_at=(SELECT at FROM t) AT TIME ZONE 'UTC')
         SELECT EXTRACT(ISODOW FROM at)::int,EXTRACT(ISODOW FROM at+INTERVAL '1 day')::int FROM t",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    for (query, hours) in [
        ("days=7", json!([[utc, 23, 2]])),
        ("days=7&tz=UTC", json!([[utc, 23, 2]])),
        ("days=7&tz=Asia/Kolkata", json!([[next, 5, 2]])),
        ("days=7&tz=Asia%2FKolkata", json!([[next, 5, 2]])),
        // Chrome's name for it.
        ("days=7&tz=Asia/Calcutta", json!([[next, 5, 2]])),
    ] {
        let path = format!("/api/usage/overview?{query}");
        let (status, o) = call(&app, &alice, "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{o}");
        assert_eq!(o["hours"], hours, "{query}");
        assert_eq!(o["timezone"], "UTC", "the days stay UTC days");
    }
    let long = "A".repeat(5000);
    for bad in [
        "tz=Mars/Olympus",
        "tz=",
        "tz=UTC'%20OR%20'1'='1",
        "tz=%2B05:30",
        "tz=%3C%2B05%3E-05",
        &format!("tz={long}"),
    ] {
        let path = format!("/api/usage/overview?{bad}");
        let (status, o) = call(&app, &alice, "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        assert_eq!(
            o["error"]["message"].as_str().or(o["error"].as_str()),
            Some("That is not a time zone this server knows"),
            "{o}"
        );
    }
    for bad in ["days=28", "days=0", "days=x", "user=1"] {
        let path = format!("/api/usage/overview?{bad}");
        assert_eq!(
            call(&app, &alice, "GET", &path, Value::Null).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn administrators_see_who_and_what_makes_up_each_day(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let mut people = Vec::new();
    for (i, name) in ["Ann", "Ben", "Cy", "Di", "Eve", "Flo", "  "]
        .into_iter()
        .enumerate()
    {
        let person = session(&pool, "user").await;
        sqlx::query("UPDATE users SET display_name=$2,username=$3 WHERE id=$1")
            .bind(person.id)
            .bind(name)
            .bind(format!("person{i}"))
            .execute(&pool)
            .await
            .unwrap();
        // The later, the less, except the last one, who used the most.
        let tokens = if i == 6 { 9000 } else { 1000 - i as i64 };
        used(&pool, person.id, 1, "a", "chat", "completed", Some(tokens)).await;
        people.push(person.id);
    }
    used(&pool, people[0], 0, "b", "follow_up", "error", None).await;
    used(&pool, people[0], 3, "b", "follow_up", "error", None).await;
    used(&pool, people[1], 3, "b", "chat", "error", None).await;
    used(&pool, people[1], 0, "b", "chat", "completed", Some(7)).await;
    used(&pool, people[1], 0, "b", "follow_up", "interrupted", None).await;
    used(&pool, people[1], 40, "b", "chat", "error", None).await;
    let get = |query: String| {
        let (app, admin) = (app.clone(), &admin);
        async move {
            let path = format!("/api/admin/usage/overview?days=28{query}");
            let (status, o) = call(&app, admin, "GET", &path, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{o}");
            o
        }
    };
    let o = get(String::new()).await;
    assert_eq!(o["step"], "day");
    assert_eq!(o["totals"]["errors"], 3);
    assert_eq!(o["totals"]["stopped"], 1);
    assert_eq!(names(&o["splits"]["model"]), ["a", "b"]);
    assert_eq!(names(&o["splits"]["purpose"]), ["chat", "follow_up"]);
    assert_eq!(
        (&o["byModel"][0]["people"], &o["byModel"][1]["people"]),
        (&json!(7), &json!(2))
    );
    assert_eq!(
        (&o["byPurpose"][0]["people"], &o["byPurpose"][1]["people"]),
        (&json!(7), &json!(2))
    );
    // By display name, or the username of someone without one.
    let person = &o["splits"]["person"];
    assert_eq!(
        names(person),
        ["person6", "Ben", "Ann", "Cy", "Di", "other 2"]
    );
    assert_eq!(person[5]["tokens"][26], 996 + 995);
    for split in ["model", "purpose", "person"] {
        for (field, total) in [
            ("tokens", "totalTokens"),
            ("requests", "requests"),
            ("errors", "errors"),
        ] {
            let parts = o["splits"][split].as_array().unwrap();
            assert!(parts
                .iter()
                .all(|part| part[field].as_array().unwrap().len() == 28));
            let whole: i64 = parts.iter().map(|part| sum(&part[field])).sum();
            assert_eq!(o["totals"][total], whole, "{split} {field}");
        }
    }
    // Every row of the tables has its own line.
    for row in ["byModel", "people"] {
        for row in o[row].as_array().unwrap() {
            assert_eq!(row["trend"].as_array().unwrap().len(), 28);
            assert_eq!(row["totalTokens"], sum(&row["trend"]));
        }
    }
    let problems = o["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 2);
    assert_eq!(
        (
            &problems[0]["model"],
            &problems[0]["purpose"],
            &problems[0]["errors"],
            &problems[0]["requests"]
        ),
        (&json!("b"), &json!("follow_up"), &json!(2), &json!(5)),
        "against all the model's requests in the period"
    );
    assert_eq!(problems[1]["errors"], 1);
    let last: chrono::DateTime<chrono::Utc> =
        problems[0]["lastAt"].as_str().unwrap().parse().unwrap();
    assert!(
        chrono::Utc::now() - last < chrono::Duration::hours(1),
        "the latest failure"
    );

    // A search narrows the table of people and leaves the chart alone.
    let found = get("&q=flo".into()).await;
    assert_eq!(found["people"].as_array().unwrap().len(), 1);
    assert_eq!(sum(&found["people"][0]["trend"]), 995);
    assert_eq!(found["splits"], o["splits"]);

    // The filters reach the splits, the lines and the failures.
    let only = get("&model=b".into()).await;
    assert_eq!(names(&only["splits"]["model"]), ["b"]);
    assert_eq!(names(&only["splits"]["person"]), ["Ben", "Ann"]);
    assert_eq!(sum(&only["people"][0]["trend"]), 7);
    assert_eq!(only["problems"], o["problems"]);
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO user_groups(id,name) VALUES($1,'Lab')")
        .bind(group)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_group_members(group_id,user_id) VALUES($1,$2)")
        .bind(group)
        .bind(people[1])
        .execute(&pool)
        .await
        .unwrap();
    let lab = get(format!("&group={group}")).await;
    assert_eq!(names(&lab["splits"]["person"]), ["Ben"]);
    assert_eq!(lab["problems"].as_array().unwrap().len(), 1);
    assert_eq!(lab["problems"][0]["requests"], 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_workers_silent_requests_are_charged_by_their_size(pool: PgPool) {
    let user = session(&pool, "user").await;
    let used = json!({"prompt_tokens":90,"completion_tokens":10,"total_tokens":100});
    // With part of its usage reported, and with none (its whole output is assumed).
    for (usage, charged) in [(Some(&used), 100 + 1000), (None, 1000 + 256)] {
        let generation = Uuid::new_v4();
        let mut tx = pool.begin().await.unwrap();
        operations::reserve_agent_in(&mut tx, user.id, generation, "test-model", 256, 40, 300)
            .await
            .unwrap();
        operations::finish_with_output_in(
            &mut tx,
            generation,
            usage,
            "completed",
            None,
            operations::Silent::Bytes(4000),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let row: (bool, Option<i64>) = sqlx::query_as(
            "SELECT usage_complete,charged_tokens FROM generation_usage WHERE generation_id=$1",
        )
        .bind(generation)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, (false, Some(charged)));
    }
}
