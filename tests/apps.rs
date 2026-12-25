//! Apps: an administrator turns a project into an app, tries the draft, publishes it
//! and hands out keys; a key runs the published version as its maker, and stops with
//! a revoke, an unpublish or its maker losing administrator rights. Requires a
//! disposable DATABASE_URL; the steps used need no gateway.
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use http_body_util::BodyExt;
use obleth_chat::{
    apps,
    auth::{Auth, AuthConfig},
    projects, AppState,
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
    let state = state(pool).await;
    apps::router(state.clone()).merge(projects::router(state))
}
async fn state(pool: &PgPool) -> AppState {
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
    AppState::new(auth, pool.clone(), None, 4)
}
async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let result = app.clone().oneshot(request).await.unwrap();
    let status = result.status();
    let bytes = result.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}
async fn call(
    app: &Router,
    user: &Session,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    send(
        app,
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
}
/// A call to the published app, as a program with a key would make it.
async fn run(app: &Router, id: &str, key: Option<&str>, inputs: Value) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/apps/{id}/run"))
        .header("content-type", "application/json");
    if let Some(key) = key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    send(app, request.body(Body::from(inputs.to_string())).unwrap()).await
}
async fn project(pool: &PgPool, owner: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,owner_id,name) VALUES($1,$2,'Assay Lab')")
        .bind(id)
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
    id
}
fn definition(code: &str) -> Value {
    json!({
        "inputs": [{"name": "question", "type": "text", "required": true}, {"name": "samples", "type": "json"}],
        "steps": [
            {"type": "if", "id": "check", "paths": [
                {"when": [{"value": "{{inputs.question}}", "test": "is_empty"}], "steps": [
                    {"type": "response", "id": "nothing", "value": {"answer": "Ask something"}}
                ]}
            ]},
            {"type": "for_each", "id": "each", "items": "{{inputs.samples}}", "steps": [
                {"type": "code", "id": "double", "code": "return { id: item, n: index * 2 };"}
            ]},
            {"type": "code", "id": "count", "title": "Count", "code": code},
            {"type": "response", "id": "out", "value": {"answer": "You asked: {{inputs.question}}", "count": "{{steps.count}}", "items": "{{steps.each}}"}}
        ]
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn an_administrator_builds_tries_publishes_and_hands_out_keys(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let person = session(&pool, "user").await;
    let lab = project(&pool, admin.id).await;
    let theirs = project(&pool, person.id).await;
    let at = |p: Uuid| format!("/api/projects/{p}/app");

    // Only administrators, and only on a project they own.
    assert_eq!(
        call(&app, &person, "GET", &at(theirs), Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&app, &admin, "POST", &at(theirs), Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(&app, &admin, "GET", &at(lab), Value::Null).await.1,
        json!({"app": null})
    );
    let (status, created) = call(&app, &admin, "POST", &at(lab), Value::Null).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["app"]["id"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 8);
    assert_eq!(created["app"]["slug"], "assay-lab");
    assert_eq!(created["app"]["live"], false);
    assert_eq!(
        call(&app, &admin, "POST", &at(lab), Value::Null).await.0,
        StatusCode::CONFLICT
    );

    let path = format!("/api/apps/{id}");
    let (status, error) = call(
        &app,
        &admin,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": {"steps": [
        {"type": "code", "id": "a", "code": "1"}, {"type": "code", "id": "a", "code": "2"}]}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("Two steps"), "{error}");
    let (status, saved) = call(&app, &admin, "PUT", &path, json!({"name": "Assay Lab API", "description": "Samples", "definition": definition("return steps.each.length;")})).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["app"]["slug"], "assay-lab-api");

    // Trying the draft: every path, and inputs checked first.
    let test = format!("{path}/test");
    let (status, tried) = call(
        &app,
        &admin,
        "POST",
        &test,
        json!({"inputs": {"question": "Hi", "samples": ["a", "b"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(tried["status"], "completed", "{tried}");
    assert_eq!(
        tried["output"],
        json!({"answer": "You asked: Hi", "count": 2, "items": [{"id": "a", "n": 0}, {"id": "b", "n": 2}]})
    );
    let check = tried["trace"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "check")
        .unwrap();
    assert_eq!(check["path"], "Otherwise");
    let (_, early) = call(
        &app,
        &admin,
        "POST",
        &test,
        json!({"inputs": {"question": ""}}),
    )
    .await;
    assert_eq!(early["output"], json!({"answer": "Ask something"}));
    assert_eq!(
        call(&app, &admin, "POST", &test, json!({"inputs": {}}))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // A key works only once the app is published, and runs the published version.
    let (status, made) = call(
        &app,
        &admin,
        "POST",
        &format!("{path}/keys"),
        json!({"name": "pipeline"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let key = made["secret"].as_str().unwrap().to_owned();
    assert!(key.starts_with("oba_"));
    let inputs = json!({"question": "IC50?", "samples": ["S-1"]});
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, published) = call(
        &app,
        &admin,
        "POST",
        &format!("{path}/publish"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (
            published["app"]["version"].as_i64(),
            published["app"]["live"].as_bool(),
            published["app"]["changed"].as_bool()
        ),
        (Some(1), Some(true), Some(false))
    );
    let (status, answered) = run(&app, &id, Some(&key), inputs.clone()).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    assert_eq!(answered["output"]["count"], 1);
    assert_eq!(
        run(&app, &id, Some("oba_wrong"), inputs.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        run(&app, &id, None, inputs.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        run(&app, &id, Some(&key), json!({"question": "x", "extra": 1}))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // A broken draft fails its test, with the step named, while callers keep the live one.
    let (_, saved) = call(&app, &admin, "PUT", &path, json!({"name": "Assay Lab API", "definition": definition("throw new Error('bad sample');")})).await;
    assert_eq!(saved["app"]["changed"], true);
    let (_, failed) = call(
        &app,
        &admin,
        "POST",
        &test,
        json!({"inputs": {"question": "Hi"}}),
    )
    .await;
    assert_eq!(failed["status"], "failed");
    assert!(
        failed["error"]
            .as_str()
            .unwrap()
            .contains("Count: Error: bad sample")
            || failed["error"]
                .as_str()
                .unwrap()
                .contains("Count: bad sample"),
        "{failed}"
    );
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::OK
    );

    let (_, runs) = call(&app, &admin, "GET", &format!("{path}/runs"), Value::Null).await;
    let runs = runs["runs"].as_array().unwrap().clone();
    assert_eq!(runs.len(), 5);
    assert_eq!(runs.iter().filter(|r| r["trigger"] == "api").count(), 2);
    let (_, detail) = call(
        &app,
        &admin,
        "GET",
        &format!("{path}/runs/{}", runs[0]["id"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(detail["run"]["inputs"], inputs);
    assert!(!detail["run"]["trace"].as_array().unwrap().is_empty());

    // A key stops working when it is revoked, the app is unpublished, or its maker
    // is no longer an administrator.
    let (_, listed) = call(&app, &admin, "GET", &format!("{path}/keys"), Value::Null).await;
    let first = listed["keys"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        call(
            &app,
            &admin,
            "DELETE",
            &format!("{path}/keys/{first}"),
            Value::Null
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (_, made) = call(
        &app,
        &admin,
        "POST",
        &format!("{path}/keys"),
        json!({"name": "second"}),
    )
    .await;
    let key = made["secret"].as_str().unwrap().to_owned();
    sqlx::query("UPDATE users SET role = 'user' WHERE id = $1")
        .bind(admin.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE users SET role = 'admin' WHERE id = $1")
        .bind(admin.id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::OK
    );
    call(
        &app,
        &admin,
        "POST",
        &format!("{path}/unpublish"),
        Value::Null,
    )
    .await;
    assert_eq!(
        run(&app, &id, Some(&key), inputs.clone()).await.0,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        call(&app, &admin, "DELETE", &path, Value::Null).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&app, &admin, "GET", &at(lab), Value::Null).await.1,
        json!({"app": null})
    );
    let audits: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_events WHERE target_type = 'app' ORDER BY created_at, action",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for action in [
        "app.published",
        "app.key_created",
        "app.key_revoked",
        "app.unpublished",
        "app.deleted",
    ] {
        assert!(audits.iter().any(|a| a == action), "{action}: {audits:?}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn an_app_can_start_with_the_steps_a_chat_suggested(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let lab = project(&pool, admin.id).await;
    let at = format!("/api/projects/{lab}/app");
    assert_eq!(
        call(
            &app,
            &admin,
            "GET",
            &format!("/api/projects/{lab}"),
            Value::Null
        )
        .await
        .1["app"],
        Value::Null
    );
    let broken =
        json!({"definition": {"steps": [{"type": "code", "id": "Bad", "code": "return 1;"}]}});
    let (status, error) = call(&app, &admin, "POST", &at, broken).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    let (status, created) = call(
        &app,
        &admin,
        "POST",
        &at,
        json!({"description": "Answers from protocols", "definition": definition("return 3;")}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["app"]["description"], "Answers from protocols");
    assert_eq!(created["app"]["definition"]["steps"][2]["id"], "count");
    let detail = call(
        &app,
        &admin,
        "GET",
        &format!("/api/projects/{lab}"),
        Value::Null,
    )
    .await;
    assert_eq!(detail.1["app"], created["app"]["id"], "{}", detail.1);
    let id = created["app"]["id"].as_str().unwrap();
    let (status, tried) = call(
        &app,
        &admin,
        "POST",
        &format!("/api/apps/{id}/test"),
        json!({"inputs": {"question": "pH?", "samples": ["a"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(tried["output"]["count"], 3, "{tried}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_published_app_answers_on_its_chat_page_as_the_person_chatting(pool: PgPool) {
    let app = fixture(&pool).await;
    let owner = session(&pool, "admin").await;
    let other = session(&pool, "admin").await;
    let person = session(&pool, "user").await;
    let lab = project(&pool, owner.id).await;
    let (_, created) = call(
        &app,
        &owner,
        "POST",
        &format!("/api/projects/{lab}/app"),
        Value::Null,
    )
    .await;
    let id = created["app"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/apps/{id}");
    let page = format!("{path}/page");
    let chat = format!("{path}/chat");
    let steps = json!({
        "inputs": [{"name": "question", "type": "text", "required": true}, {"name": "history", "type": "json"}],
        "steps": [
            {"type": "code", "id": "turns", "code": "return (inputs.history || []).length;"},
            {"type": "response", "id": "out", "value": {"answer": "You asked: {{inputs.question}}", "turns": "{{steps.turns}}"}}
        ]
    });
    let (status, saved) = call(
        &app,
        &owner,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": steps}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // Nothing to chat with until it's published.
    assert_eq!(
        call(&app, &other, "GET", &page, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    call(
        &app,
        &owner,
        "POST",
        &format!("{path}/publish"),
        Value::Null,
    )
    .await;

    // Any administrator can open it; only the owner gets a way back to the project.
    let (status, shown) = call(&app, &other, "GET", &page, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["app"]["message"], "question");
    assert_eq!(shown["app"]["history"], true);
    assert_eq!(shown["app"]["missing"], json!([]));
    assert_eq!(shown["app"]["projectId"], Value::Null);
    let (_, mine) = call(&app, &owner, "GET", &page, Value::Null).await;
    assert_eq!(mine["app"]["projectId"], json!(lab));
    assert_eq!(
        call(&app, &person, "GET", &page, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );

    let (status, reply) = call(
        &app,
        &other,
        "POST",
        &chat,
        json!({"message": "  Hi  ", "history": [{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["status"], "completed", "{reply}");
    assert_eq!(
        reply["output"],
        json!({"answer": "You asked: Hi", "turns": 2})
    );
    // A long conversation still fits the request; the oldest turns are left out.
    let long = "x".repeat(30_000);
    let (status, reply) = call(
        &app,
        &other,
        "POST",
        &chat,
        json!({"message": "Hi", "history": [
            {"role": "user", "content": long}, {"role": "assistant", "content": long},
            {"role": "user", "content": long}, {"role": "assistant", "content": long}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["output"]["turns"], 3, "{reply}");
    let (status, error) = call(
        &app,
        &other,
        "POST",
        &chat,
        json!({"message": "Hi", "history": [{"role": "system", "content": "x"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");
    assert_eq!(
        call(&app, &other, "POST", &chat, json!({"message": "  "}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );

    // The run is the chatter's, listed for the owner.
    let actor: Uuid =
        sqlx::query_scalar("SELECT actor_id FROM app_runs WHERE app_id = $1 AND trigger = 'chat'")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(actor, other.id);
    let (_, runs) = call(&app, &owner, "GET", &format!("{path}/runs"), Value::Null).await;
    assert_eq!(runs["runs"][0]["trigger"], "chat");

    // A required input a chat can't fill shows on the page, and stops a message.
    let needs = json!({
        "inputs": [{"name": "question", "type": "text", "required": true}, {"name": "limit", "type": "number", "required": true}],
        "steps": [{"type": "response", "id": "out", "value": "{{inputs.question}}"}]
    });
    call(
        &app,
        &owner,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": needs}),
    )
    .await;
    call(
        &app,
        &owner,
        "POST",
        &format!("{path}/publish"),
        Value::Null,
    )
    .await;
    let (_, shown) = call(&app, &other, "GET", &page, Value::Null).await;
    assert_eq!(shown["app"]["missing"], json!(["limit"]));
    assert_eq!(shown["app"]["history"], false);
    let (status, error) = call(&app, &other, "POST", &chat, json!({"message": "Hi"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error.to_string().contains("limit"), "{error}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_old_run_stays_when_the_app_runs_again(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let lab = project(&pool, admin.id).await;
    let (status, created) = call(
        &app,
        &admin,
        "POST",
        &format!("/api/projects/{lab}/app"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["app"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/apps/{id}");
    let (status, saved) = call(
        &app,
        &admin,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": definition("return 1;")}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let test = format!("{path}/test");
    let inputs = json!({"inputs": {"question": "Hi"}});
    let (status, first) = call(&app, &admin, "POST", &test, inputs.clone()).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first = first["runId"].as_str().unwrap().to_owned();

    // The person comes back a year later and runs the app again.
    sqlx::query("UPDATE app_runs SET started_at = NOW() - INTERVAL '400 days', finished_at = NOW() - INTERVAL '400 days' WHERE app_id = $1")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let (status, second) = call(&app, &admin, "POST", &test, inputs).await;
    assert_eq!(status, StatusCode::OK, "{second}");

    let (_, runs) = call(&app, &admin, "GET", &format!("{path}/runs"), Value::Null).await;
    let runs = runs["runs"].as_array().unwrap().clone();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[1]["id"], first.as_str());
    let (status, detail) = call(
        &app,
        &admin,
        "GET",
        &format!("{path}/runs/{first}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["run"]["inputs"]["question"], "Hi", "{detail}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_of_loops_inside_loops_stops_at_its_step_limit(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let lab = project(&pool, admin.id).await;
    let (status, created) = call(
        &app,
        &admin,
        "POST",
        &format!("/api/projects/{lab}/app"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let path = format!("/api/apps/{}", created["app"]["id"].as_str().unwrap());
    // A hundred items, three loops deep: a million passes if nothing stopped it.
    let nested = json!({
        "inputs": [{"name": "samples", "type": "json"}],
        "steps": [{"type": "for_each", "id": "a", "items": "{{inputs.samples}}", "steps": [
            {"type": "for_each", "id": "b", "items": "{{inputs.samples}}", "steps": [
                {"type": "for_each", "id": "c", "items": "{{inputs.samples}}", "steps": [
                    {"type": "response", "id": "out", "value": "{{item}}"}
                ]}
            ]}
        ]}]
    });
    let (status, saved) = call(
        &app,
        &admin,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": nested}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let samples: Vec<u32> = (0..100).collect();
    let (status, tried) = call(
        &app,
        &admin,
        "POST",
        &format!("{path}/test"),
        json!({"inputs": {"samples": samples}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{tried}");
    assert_eq!(tried["status"], "failed", "{}", tried["error"]);
    assert!(
        tried["error"]
            .as_str()
            .unwrap()
            .contains("more than 20000 steps"),
        "{}",
        tried["error"]
    );
    // The record keeps the first steps and the failure, not every pass.
    let kept = tried["trace"].as_array().unwrap().len();
    assert!((1000..=1020).contains(&kept), "{kept}");
    let (status, recorded): (String, i32) =
        sqlx::query_as("SELECT status, jsonb_array_length(trace) FROM app_runs WHERE id = $1")
            .bind(Uuid::parse_str(tried["runId"].as_str().unwrap()).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((status.as_str(), recorded as usize), ("failed", kept));
}

/// A Response in a branch inside For each is that item's result: the item's later steps
/// do not run, and the other items run as before, in order.
#[sqlx::test(migrations = "./migrations")]
async fn a_response_in_a_branch_ends_its_item(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let lab = project(&pool, admin.id).await;
    let (_, created) = call(
        &app,
        &admin,
        "POST",
        &format!("/api/projects/{lab}/app"),
        Value::Null,
    )
    .await;
    let path = format!("/api/apps/{}", created["app"]["id"].as_str().unwrap());
    let definition = json!({
        "inputs": [{"name": "samples", "type": "json"}],
        "steps": [{"type": "for_each", "id": "each", "items": "{{inputs.samples}}", "steps": [
            {"type": "if", "id": "check", "paths": [
                {"when": [{"value": "{{item}}", "test": "equals", "to": "early"}], "steps": [
                    {"type": "response", "id": "answer", "value": "answered early"}
                ]}
            ]},
            {"type": "code", "id": "late", "code": "return 'late ' + item;"}
        ]}]
    });
    let (status, saved) = call(
        &app,
        &admin,
        "PUT",
        &path,
        json!({"name": "Assay Lab", "definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, tried) = call(
        &app,
        &admin,
        "POST",
        &format!("{path}/test"),
        json!({"inputs": {"samples": ["early", "b"]}}),
    )
    .await;
    assert_eq!(tried["status"], "completed", "{tried}");
    assert_eq!(tried["output"], json!(["answered early", "late b"]));
    let late = tried["trace"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["id"] == "late")
        .count();
    assert_eq!(late, 1, "{tried}");
}

// ---- Runs that last ----

/// A published app of this administrator's: its id.
async fn published(app: &Router, pool: &PgPool, admin: &Session, definition: Value) -> String {
    let project = project(pool, admin.id).await;
    let path = format!("/api/projects/{project}/app");
    let (status, made) = call(app, admin, "POST", &path, json!({"definition": definition})).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["app"]["id"].as_str().unwrap().to_owned();
    let path = format!("/api/apps/{id}/publish");
    let (status, _) = call(app, admin, "POST", &path, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    id
}
async fn ended(app: &Router, user: &Session, id: &str, run: &str) -> Value {
    for _ in 0..200 {
        let path = format!("/api/apps/{id}/mine/{run}");
        let (status, found) = call(app, user, "GET", &path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{found}");
        if found["run"]["status"] != "running" {
            return found["run"].clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the run did not end");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_form_run_goes_on_by_itself_and_is_the_persons_own(pool: PgPool) {
    let app = fixture(&pool).await;
    let (admin, other, member) = (
        session(&pool, "admin").await,
        session(&pool, "admin").await,
        session(&pool, "user").await,
    );
    let id = published(&app, &pool, &admin, json!({
        "inputs": [{"name": "energy", "type": "number", "required": true, "description": "Beam energy in keV"}],
        "steps": [{"type": "code", "id": "double", "code": "return inputs.energy * 2;"}]
    })).await;
    let (_, page) = call(
        &app,
        &admin,
        "GET",
        &format!("/api/apps/{id}/page"),
        Value::Null,
    )
    .await;
    assert_eq!(page["app"]["form"], true);
    assert_eq!(page["app"]["globus"], false);
    assert_eq!(
        page["app"]["inputs"][0]["description"],
        "Beam energy in keV"
    );
    let mine = format!("/api/apps/{id}/mine");
    let (status, _) = call(&app, &member, "POST", &mine, json!({"inputs": {}})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&app, &admin, "POST", &mine, json!({"inputs": {}})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (status, started) = call(
        &app,
        &admin,
        "POST",
        &mine,
        json!({"inputs": {"energy": 12}}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let run = started["runId"].as_str().unwrap();
    let done = ended(&app, &admin, &id, run).await;
    assert_eq!(done["status"], "completed", "{done}");
    assert_eq!(done["output"].as_f64(), Some(24.0));
    assert!(done["trace"][0]["output"].is_null());
    // Another administrator neither lists nor opens it; the app's owner sees the trace.
    let (_, theirs) = call(&app, &other, "GET", &mine, Value::Null).await;
    assert_eq!(theirs["runs"], json!([]));
    let (status, _) = call(&app, &other, "GET", &format!("{mine}/{run}"), Value::Null).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, runs) = call(&app, &admin, "GET", &mine, Value::Null).await;
    assert_eq!(runs["runs"][0]["inputs"]["energy"], 12);
    let path = format!("/api/apps/{id}/runs/{run}");
    let (_, seen) = call(&app, &admin, "GET", &path, Value::Null).await;
    assert_eq!(seen["run"]["trigger"], "form");
    assert_eq!(seen["run"]["trace"][0]["output"], "24");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_taken_up_again_keeps_what_it_had_finished(pool: PgPool) {
    let app = fixture(&pool).await;
    let state = state(&pool).await;
    let admin = session(&pool, "admin").await;
    let definition = json!({
        "inputs": [{"name": "n", "type": "number"}],
        "steps": [
            {"type": "code", "id": "first", "code": "return 'ran again';"},
            {"type": "if", "id": "which", "paths": [{"when": [{"code": "false"}], "steps": [
                {"type": "for_each", "id": "each", "items": "{{steps.list}}", "steps": [
                    {"type": "code", "id": "one", "code": "return 'ran ' + index;"}
                ]}
            ]}], "otherwise": [{"type": "code", "id": "no", "code": "return 'wrong path';"}]},
            {"type": "response", "id": "out", "value": {"first": "{{steps.first}}", "each": "{{steps.each}}", "list": "{{steps.list}}"}}
        ]
    });
    // The list the loop goes through, ahead of it.
    let mut definition = definition;
    definition["steps"].as_array_mut().unwrap().insert(
        1,
        json!({"type": "code", "id": "list", "code": "return [7, 8, 9];"}),
    );
    let id = published(&app, &pool, &admin, definition.clone()).await;
    let run = Uuid::new_v4();
    sqlx::query("INSERT INTO app_runs(id,app_id,version,trigger,actor_id,inputs,definition,claim,claimed_until) VALUES($1,$2,1,'form',$3,'{\"n\":1}',$4,gen_random_uuid(),NOW()-INTERVAL '1 minute')")
        .bind(run).bind(&id).bind(admin.id).bind(&definition).execute(&pool).await.unwrap();
    for (place, output, entry) in [
        (
            "first",
            json!({"value": "kept"}),
            json!({"id": "first", "type": "code", "title": "", "ms": 5, "ok": true, "output": "kept"}),
        ),
        ("which#path", json!({"value": 0}), Value::Null),
        (
            "each[1]/one",
            json!({"value": null}),
            json!({"id": "one", "type": "code", "title": "", "ms": 5, "ok": true, "output": "null"}),
        ),
    ] {
        sqlx::query("INSERT INTO app_run_steps(run_id,place,output,entry) VALUES($1,$2,$3,NULLIF($4,'null'::jsonb))")
            .bind(run).bind(place).bind(output).bind(entry).execute(&pool).await.unwrap();
    }
    assert_eq!(apps::lasting::sweep(&state).await.unwrap(), 1);
    // Held now, so nobody else takes it.
    assert_eq!(apps::lasting::sweep(&state).await.unwrap(), 0);
    let done = ended(&app, &admin, &id, &run.to_string()).await;
    assert_eq!(done["status"], "completed", "{done}");
    // The step that had finished, the path taken and the item done, even one that gave
    // nothing, stay; the rest runs.
    assert_eq!(
        done["output"],
        json!({"first": "kept", "each": ["ran 0", null, "ran 2"], "list": [7, 8, 9]})
    );
    let ids: Vec<&str> = done["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.iter().filter(|i| **i == "first").count(), 1);
    assert_eq!(ids.iter().filter(|i| **i == "one").count(), 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_person_stops_a_run_and_has_only_so_many_going(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let id = published(&app, &pool, &admin, json!({
        "inputs": [{"name": "n", "type": "number"}],
        "steps": [{"type": "code", "id": "quick", "code": "return 1;"}, {"type": "code", "id": "slow", "code": "while (true) {}"}]
    })).await;
    let mine = format!("/api/apps/{id}/mine");
    let mut runs = vec![];
    for _ in 0..5 {
        let (status, started) = call(&app, &admin, "POST", &mine, json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        runs.push(started["runId"].as_str().unwrap().to_owned());
    }
    let (status, _) = call(&app, &admin, "POST", &mine, json!({})).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let stop = format!("{mine}/{}/stop", runs[0]);
    let (status, _) = call(&app, &admin, "POST", &stop, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stopped = ended(&app, &admin, &id, &runs[0]).await;
    assert_eq!(stopped["error"], "Stopped");
    // The others end by themselves, and the stopped one stays stopped.
    let failed = ended(&app, &admin, &id, &runs[1]).await;
    assert_eq!(failed["status"], "failed");
    assert_ne!(failed["error"], "Stopped");
    assert_eq!(failed["trace"][0]["id"], "quick");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let still = ended(&app, &admin, &id, &runs[0]).await;
    assert_eq!(still["error"], "Stopped");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_try_can_go_on_in_the_background(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let id = published(
        &app,
        &pool,
        &admin,
        json!({"inputs": [], "steps": [{"type": "code", "id": "one", "code": "return 1;"}]}),
    )
    .await;
    let path = format!("/api/apps/{id}/test");
    let (status, started) = call(&app, &admin, "POST", &path, json!({"background": true})).await;
    assert_eq!(status, StatusCode::OK, "{started}");
    let path = format!("/api/apps/{id}/runs/{}", started["runId"].as_str().unwrap());
    for _ in 0..100 {
        let (_, found) = call(&app, &admin, "GET", &path, Value::Null).await;
        if found["run"]["status"] == "completed" {
            assert_eq!(found["run"]["version"], 0);
            assert_eq!(found["run"]["trace"][0]["output"], "1");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the try did not end");
}

/// A run as another replica left it: going, with nobody renewing its claim.
async fn left(pool: &PgPool, app: &str, person: Uuid, definition: &Value) -> Uuid {
    let run = Uuid::new_v4();
    sqlx::query("INSERT INTO app_runs(id,app_id,version,trigger,actor_id,inputs,definition,claim,claimed_until) VALUES($1,$2,1,'form',$3,'{}',$4,gen_random_uuid(),NOW()-INTERVAL '1 minute')")
        .bind(run).bind(app).bind(person).bind(definition).execute(pool).await.unwrap();
    run
}
async fn crashes(pool: &PgPool, run: Uuid) -> i32 {
    sqlx::query_scalar("SELECT crashes FROM app_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_that_keeps_losing_its_replica_is_given_up(pool: PgPool) {
    let app = fixture(&pool).await;
    let state = state(&pool).await;
    let admin = session(&pool, "admin").await;
    let definition = json!({"inputs": [], "steps": [
        {"type": "code", "id": "quick", "code": "return 1;"},
        {"type": "code", "id": "slow", "code": "while (true) {}"}
    ]});
    let id = published(&app, &pool, &admin, definition.clone()).await;
    // Twice already with no step finished: a third time it is not taken up.
    let run = left(&pool, &id, admin.id, &definition).await;
    sqlx::query("UPDATE app_runs SET crashes = 2, now = '{\"title\": \"Read all\"}' WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    apps::lasting::sweep(&state).await.unwrap();
    let done = ended(&app, &admin, &id, &run.to_string()).await;
    let error = done["error"].as_str().unwrap();
    assert!(error.contains("stopped 3 times"), "{error}");
    assert!(error.contains("Read all"), "{error}");
    assert_eq!(done["trace"], json!([]));

    // A step finished in between starts the count again.
    let run = left(&pool, &id, admin.id, &definition).await;
    sqlx::query("UPDATE app_runs SET crashes = 1 WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    apps::lasting::sweep(&state).await.unwrap();
    for _ in 0..100 {
        if crashes(&pool, run).await == 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the count did not start again");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_replica_that_shuts_down_hands_its_runs_over_uncounted(pool: PgPool) {
    let (closing, next) = (state(&pool).await, state(&pool).await);
    let app = apps::router(closing.clone());
    let admin = session(&pool, "admin").await;
    let id = published(
        &app,
        &pool,
        &admin,
        json!({"inputs": [], "steps": [{"type": "code", "id": "slow", "code": "while (true) {}"}]}),
    )
    .await;
    let mine = format!("/api/apps/{id}/mine");
    let (_, started) = call(&app, &admin, "POST", &mine, json!({})).await;
    let run = Uuid::parse_str(started["runId"].as_str().unwrap()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    closing.shutdown.cancel();
    // Chat waits for this before it closes the database, so none is left to run out.
    apps::lasting::handed_over(std::time::Duration::from_secs(10)).await;
    let claim: Option<Uuid> = sqlx::query_scalar("SELECT claim FROM app_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(claim, None);
    assert_eq!(apps::lasting::sweep(&next).await.unwrap(), 1);
    assert_eq!(crashes(&pool, run).await, 0);
    let done = ended(&app, &admin, &id, &run.to_string()).await;
    assert!(done["error"].as_str().unwrap().contains("5 seconds"));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_the_database_could_not_give_is_not_counted_as_a_crash(pool: PgPool) {
    let app = fixture(&pool).await;
    let state = state(&pool).await;
    let admin = session(&pool, "admin").await;
    let definition =
        json!({"inputs": [], "steps": [{"type": "code", "id": "one", "code": "return 1;"}]});
    let id = published(&app, &pool, &admin, definition.clone()).await;
    let run = left(&pool, &id, admin.id, &definition).await;
    // Its last holder died. Those after it only cannot read what the run needs.
    sqlx::query("ALTER TABLE project_collections RENAME TO away")
        .execute(&pool)
        .await
        .unwrap();
    let mut taken = 0;
    for _ in 0..200 {
        taken += apps::lasting::sweep(&state).await.unwrap();
        if taken == 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!((taken, crashes(&pool, run).await), (4, 1));
    sqlx::query("ALTER TABLE away RENAME TO project_collections")
        .execute(&pool)
        .await
        .unwrap();
    for _ in 0..200 {
        apps::lasting::sweep(&state).await.unwrap();
        let status: String = sqlx::query_scalar("SELECT status FROM app_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
        if status == "completed" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the run did not go on");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_item_that_is_done_keeps_its_result_and_not_what_its_steps_gave(pool: PgPool) {
    let app = fixture(&pool).await;
    let state = state(&pool).await;
    let admin = session(&pool, "admin").await;
    let definition = json!({"inputs": [], "steps": [
        {"type": "code", "id": "list", "code": "return [1, 2];"},
        {"type": "for_each", "id": "each", "items": "{{steps.list}}", "concurrency": 1, "steps": [
            {"type": "code", "id": "read", "code": "return 'long ' + item;"},
            {"type": "code", "id": "sum", "code": "if (item === 2) while (true) {} return 'short';"}
        ]}
    ]});
    let id = published(&app, &pool, &admin, definition.clone()).await;
    let mine = format!("/api/apps/{id}/mine");
    let (_, started) = call(&app, &admin, "POST", &mine, json!({})).await;
    let run = Uuid::parse_str(started["runId"].as_str().unwrap()).unwrap();
    let mut rows: Vec<(String, Option<Value>, bool)> = vec![];
    for _ in 0..100 {
        rows = sqlx::query_as(
            "SELECT place, output, entry IS NOT NULL FROM app_run_steps WHERE run_id = $1 ORDER BY seq",
        )
        .bind(run)
        .fetch_all(&pool)
        .await
        .unwrap();
        if rows.iter().any(|(place, _, _)| place == "each[1]/read") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let kept = |place: &str, output: Value, listed: bool| {
        let output = (!output.is_null()).then(|| json!({"value": output}));
        (place.to_owned(), output, listed)
    };
    assert_eq!(
        rows,
        vec![
            kept("list", json!([1, 2]), true),
            kept("each[0]/read", Value::Null, true),
            kept("each[0]/sum", Value::Null, true),
            kept("each[0]", json!("short"), false),
            kept("each[1]/read", json!("long 2"), true),
        ]
    );
    // Taken up from there, the item is not walked again.
    let again = left(&pool, &id, admin.id, &definition).await;
    for (place, output) in [("list", json!([1])), ("each[0]", json!("kept"))] {
        sqlx::query("INSERT INTO app_run_steps(run_id,place,output) VALUES($1,$2,$3)")
            .bind(again)
            .bind(place)
            .bind(json!({"value": output}))
            .execute(&pool)
            .await
            .unwrap();
    }
    apps::lasting::sweep(&state).await.unwrap();
    let done = ended(&app, &admin, &id, &again.to_string()).await;
    assert_eq!(done["output"], json!(["kept"]), "{done}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_long_run_shows_its_first_thousand_steps(pool: PgPool) {
    let app = fixture(&pool).await;
    let admin = session(&pool, "admin").await;
    let definition = json!({"inputs": [], "steps": [
        {"type": "code", "id": "list", "code": "return [...Array(11).keys()];"},
        {"type": "for_each", "id": "a", "items": "{{steps.list}}", "steps": [
            {"type": "for_each", "id": "b", "items": "{{steps.list}}", "steps": [
                {"type": "for_each", "id": "c", "items": "{{steps.list}}", "steps": [
                    {"type": "search", "id": "never", "query": "x"}
                ]}
            ]}
        ]}
    ]});
    let id = published(&app, &pool, &admin, definition.clone()).await;
    let run = left(&pool, &id, admin.id, &definition).await;
    // As an earlier replica may have left it: more lines than a trace takes.
    sqlx::query(
        "INSERT INTO app_run_steps(run_id, place, output, entry)
         SELECT $1, 'a[' || n || ']/x', '{\"value\": 1}', jsonb_build_object('id', 'x' || n, 'type', 'code', 'ok', true, 'output', 'what it gave')
         FROM generate_series(1, 1300) n",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    let (_, mine) = call(
        &app,
        &admin,
        "GET",
        &format!("/api/apps/{id}/mine/{run}"),
        Value::Null,
    )
    .await;
    let lines = mine["run"]["trace"].as_array().unwrap();
    assert_eq!((lines.len(), &lines[999]["id"]), (1000, &json!("x1000")));
    assert!(lines.iter().all(|l| l["output"].is_null()));
    let path = format!("/api/apps/{id}/runs/{run}");
    let (_, owners) = call(&app, &admin, "GET", &path, Value::Null).await;
    let lines = owners["run"]["trace"].as_array().unwrap();
    assert_eq!(
        (lines.len(), &lines[0]["output"]),
        (1000, &json!("what it gave"))
    );
    // A run writes no more lines than that itself.
    let definition = json!({"inputs": [], "steps": [
        {"type": "code", "id": "list", "code": "return [...Array(34).keys()];"},
        {"type": "for_each", "id": "a", "items": "{{steps.list}}", "steps": [
            {"type": "for_each", "id": "b", "items": "{{steps.list}}", "steps": [
                {"type": "response", "id": "out", "value": "{{item}}"}
            ]}
        ]},
        {"type": "code", "id": "slow", "code": "while (true) {}"}
    ]});
    let id = published(&app, &pool, &admin, definition).await;
    let mine = format!("/api/apps/{id}/mine");
    let (_, started) = call(&app, &admin, "POST", &mine, json!({})).await;
    let run = Uuid::parse_str(started["runId"].as_str().unwrap()).unwrap();
    for _ in 0..400 {
        let (done, lines): (bool, i64) = sqlx::query_as(
            "SELECT COALESCE(BOOL_OR(place = 'a'), false), COUNT(entry) FROM app_run_steps WHERE run_id = $1",
        )
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
        if done {
            assert_eq!(lines, 1000);
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the loops did not end");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_ends_with_its_persons_right_to_run_apps(pool: PgPool) {
    let state = state(&pool).await;
    let app = apps::router(state.clone());
    let (owner, other) = (session(&pool, "admin").await, session(&pool, "admin").await);
    let id = published(
        &app,
        &pool,
        &owner,
        json!({"inputs": [], "steps": [{"type": "for_each", "id": "each", "items": "{{steps.none}}", "steps": []}, {"type": "code", "id": "slow", "code": "while (true) {}"}]}),
    )
    .await;
    let mine = format!("/api/apps/{id}/mine");
    let (_, started) = call(&app, &other, "POST", &mine, json!({})).await;
    let run = Uuid::parse_str(started["runId"].as_str().unwrap()).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    sqlx::query("UPDATE users SET enabled = FALSE WHERE id = $1")
        .bind(other.id)
        .execute(&pool)
        .await
        .unwrap();
    // The holder looks again within 20 seconds; a wake makes it look now.
    state.wakeups.send(&pool, &format!("app-run:{run}")).await;
    for _ in 0..100 {
        apps::lasting::sweep(&state).await.unwrap();
        let (status, error): (String, Option<String>) =
            sqlx::query_as("SELECT status, error FROM app_runs WHERE id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
        if status != "running" {
            assert_eq!(
                error.unwrap(),
                "The person who started this can no longer run apps"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the run went on without its person");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_apps_owner_stops_anyones_run_of_it(pool: PgPool) {
    let app = fixture(&pool).await;
    let (owner, other) = (session(&pool, "admin").await, session(&pool, "admin").await);
    let id = published(
        &app,
        &pool,
        &owner,
        json!({"inputs": [], "steps": [{"type": "code", "id": "slow", "code": "while (true) {}"}]}),
    )
    .await;
    let mine = format!("/api/apps/{id}/mine");
    let (_, started) = call(&app, &other, "POST", &mine, json!({})).await;
    let run = started["runId"].as_str().unwrap().to_owned();
    // Not through the page's own Stop, and nobody else through the owner's.
    let (status, _) = call(
        &app,
        &owner,
        "POST",
        &format!("{mine}/{run}/stop"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let stop = format!("/api/apps/{id}/runs/{run}/stop");
    let (status, _) = call(&app, &other, "POST", &stop, json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&app, &owner, "POST", &stop, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stopped = ended(&app, &other, &id, &run).await;
    assert_eq!(stopped["error"], "Stopped by the app's owner");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_form_filled_in_for_an_older_version_is_not_run(pool: PgPool) {
    let app = fixture(&pool).await;
    let (admin, other) = (session(&pool, "admin").await, session(&pool, "admin").await);
    let id = published(
        &app,
        &pool,
        &admin,
        json!({"inputs": [], "steps": [{"type": "code", "id": "one", "code": "return 1;"}]}),
    )
    .await;
    let path = format!("/api/apps/{id}/page");
    let (_, page) = call(&app, &other, "GET", &path, Value::Null).await;
    assert_eq!(page["app"]["owner"], "Test user");
    assert_eq!(page["app"]["places"], json!([]));
    assert_eq!(page["app"]["version"], 1);
    call(
        &app,
        &admin,
        "POST",
        &format!("/api/apps/{id}/publish"),
        json!({}),
    )
    .await;
    let mine = format!("/api/apps/{id}/mine");
    let (status, refused) = call(&app, &other, "POST", &mine, json!({"version": 1})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    for body in [json!({"version": 2}), json!({})] {
        let (status, _) = call(&app, &other, "POST", &mine, body).await;
        assert_eq!(status, StatusCode::ACCEPTED);
    }
}
