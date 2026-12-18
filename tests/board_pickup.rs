//! A board's pickup end to end: a scripted gateway whose model works cards with
//! board_update, cards handed over and taken back, how each ending leaves the card,
//! an answer that sends a card back to the assistant, and who may do what. Requires a
//! disposable DATABASE_URL.
mod common;
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::{sse::Event, IntoResponse, Sse},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use common::Chats;
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    gateway::Gateway,
    router, AppState,
};
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:8085";
const PASSWORD: &str = "fixture-only-password-42";
/// A project name as long as people make them.
const PROJECT: &str =
    "Decode throughput under continuous batching on mixed GPU partitions (workshop paper)";

type Seen = Arc<Mutex<Vec<Value>>>;
/// The tool calls the scripted model makes in its first round of each turn.
type Script = Arc<Mutex<Value>>;

/// Calls the scripted tools, then answers in a line. A message that says "slowly"
/// waits a minute first.
async fn chat(
    axum::extract::State((seen, script)): axum::extract::State<(Seen, Script)>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    seen.lock().unwrap().push(body.clone());
    let messages = body["messages"].as_array().unwrap();
    let answered = messages.last().is_some_and(|m| m["role"] == "tool");
    let slow = messages.iter().any(|m| {
        m["role"] == "user" && m["content"].as_str().is_some_and(|c| c.contains("slowly"))
    });
    let calls = script.lock().unwrap().clone();
    let stream = async_stream::stream! {
        if slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if !answered && calls.as_array().is_some_and(|c| !c.is_empty()) {
            yield Ok::<_, Infallible>(Event::default().data(json!({"choices":[{"delta":{"tool_calls":calls}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110}}).to_string()));
        } else {
            yield Ok(Event::default().data(json!({"choices":[{"delta":{"content":"Plotted the sweep."}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":300,"completion_tokens":20,"total_tokens":320}}).to_string()));
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    Sse::new(stream)
}

struct Fixture {
    app: Router,
    state: AppState,
    pool: PgPool,
    seen: Seen,
    script: Script,
}

fn calls(list: &[(&str, &str, Value)]) -> Value {
    Value::Array(
        list.iter()
            .enumerate()
            .map(|(i, (id, name, args))| json!({"index":i,"id":id,"function":{"name":name,"arguments":args.to_string()}}))
            .collect(),
    )
}

async fn fixture(pool: PgPool) -> Fixture {
    let seen: Seen = Arc::default();
    let script: Script = Arc::new(Mutex::new(json!([])));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mocks = Router::new()
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data":[{"id":"fixture-model"}]})) }),
        )
        .route(
            "/model/info",
            get(|| async {
                Json(json!({"data":[{"model_name":"fixture-model","model_info":{"mode":"chat","supports_function_calling":true}}]}))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(chat).with_state((seen.clone(), script.clone())),
        );
    tokio::spawn(async move { axum::serve(listener, mocks).await.unwrap() });
    let pem = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)
        .unwrap()
        .to_pkcs8_pem(Default::default())
        .unwrap();
    let gateway = Gateway::new(
        format!("http://{address}").parse().unwrap(),
        pem.as_bytes(),
        ORIGIN.into(),
        "obleth".into(),
    )
    .unwrap();
    let auth = Auth::new(
        pool.clone(),
        AuthConfig {
            origin: ORIGIN.into(),
            session_hours: 12,
            bootstrap_username: Some("test-admin".into()),
            bootstrap_password: Some(PASSWORD.into()),
            oidc: None,
            login_rate_per_minute: 1000,
            ..AuthConfig::default()
        },
    )
    .await
    .unwrap();
    let mut state = AppState::new(auth, pool.clone(), Some(gateway), 4);
    state.followups_enabled = false;
    Fixture {
        app: router(state.clone(), "branding".into()),
        state,
        pool,
        seen,
        script,
    }
}

struct Session {
    id: Uuid,
    cookie: String,
    csrf: String,
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    session: &Session,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &session.cookie)
        .header("x-csrf-token", &session.csrf)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(f: &Fixture) -> Session {
    let request = Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("origin", ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"username":"test-admin","password":PASSWORD}).to_string(),
        ))
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let id = sqlx::query_scalar("SELECT id FROM users WHERE username = 'test-admin'")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    Session {
        id,
        cookie,
        csrf: body["csrfToken"].as_str().unwrap().to_owned(),
    }
}

/// Another person with a session of their own.
async fn person(pool: &PgPool, name: &str) -> Session {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,username,display_name,role,last_active_at)VALUES($1,$2,$3,'user',NOW())")
        .bind(id)
        .bind(format!("test_{}", id.simple()))
        .bind(name)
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

/// Routines on, a project of the person's with the long name, and their pickup for
/// its board.
async fn setup(f: &Fixture, me: &Session) -> (Uuid, String) {
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/admin/routines",
        json!({"enabled":true,"minHours":4,"maxDays":90,"idleDays":14,"perPerson":10,"maxMinutes":30,"atOnce":4}),
        me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects (id, owner_id, name) VALUES ($1, $2, $3)")
        .bind(project)
        .bind(me.id)
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/pickup"),
        json!({"model":"fixture-model","schedule":{"kind":"weekdays","time":"08:00"},"timeZone":"Europe/Berlin",
            "prompt":"Plots go in figures/, as PDF.","cardsPerSlot":2}),
        me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (project, body["routine"]["id"].as_str().unwrap().to_owned())
}

async fn add(f: &Fixture, me: &Session, project: Uuid, title: &str, status: &str) -> Uuid {
    let (code, body) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{project}/cards"),
        json!({"title": title, "status": status}),
        me,
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    body["card"]["id"].as_str().unwrap().parse().unwrap()
}

fn short(id: Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}

async fn hand(f: &Fixture, me: &Session, project: Uuid, card: Uuid) -> (StatusCode, Value) {
    call(
        &f.app,
        "POST",
        &format!("/api/projects/{project}/cards/{card}/hand"),
        json!({}),
        me,
    )
    .await
}

/// The newest run on the card, once there is one.
async fn run_of(pool: &PgPool, card: Uuid) -> Uuid {
    for _ in 0..100 {
        let run: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM routine_runs WHERE card_id = $1 ORDER BY started_at DESC LIMIT 1",
        )
        .bind(card)
        .fetch_optional(pool)
        .await
        .unwrap();
        if let Some(run) = run {
            return run;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no run on the card");
}

/// Waits for a run to end: its outcome, summary and chat.
async fn ended(pool: &PgPool, run: Uuid) -> (String, String, Option<Uuid>) {
    for _ in 0..300 {
        let row: (String, String, Option<Uuid>) = sqlx::query_as(
            "SELECT status, summary, conversation_id FROM routine_runs WHERE id = $1",
        )
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap();
        if row.0 != "running" {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the run did not end");
}

async fn card(f: &Fixture, me: &Session, project: Uuid, id: Uuid) -> Value {
    let (status, body) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/cards/{id}"),
        Value::Null,
        me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn last_request(seen: &Seen) -> Value {
    seen.lock().unwrap().last().unwrap().clone()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_card_handed_over_is_worked_on_its_own_and_marked_done(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Plot the decode sweep", "idea").await;
    *f.script.lock().unwrap() = calls(&[(
        "call_done",
        "board_update",
        json!({"card": short(id), "move_to": "done", "progress": "Plotted in figures/decode.pdf"}),
    )]);
    let (status, body) = hand(&f, &me, project, id).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run = run_of(&f.pool, id).await;
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("reported", "Marked “Plot the decode sweep” done")
    );
    let chat = chat.unwrap();
    let opened = card(&f, &me, project, id).await;
    assert_eq!(opened["card"]["status"], "done");
    assert_eq!(opened["card"]["chat"]["id"], json!(chat));
    assert_eq!(opened["card"]["pickup"], json!({"running": false}));
    assert!(opened["card"]["queued"].is_null());
    let actions: Vec<(&str, &str)> = opened["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap(), e["actor"].as_str().unwrap()))
        .collect();
    assert_eq!(
        actions,
        [
            ("made", "person"),
            ("picked", "assistant"),
            ("done", "assistant")
        ]
    );
    // A new chat in the project, titled from the card, shown once the run ended.
    let (title, in_project, archived): (String, Option<Uuid>, bool) =
        sqlx::query_as("SELECT title, project_id, archived FROM conversations WHERE id = $1")
            .bind(chat)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        (title.as_str(), in_project, archived),
        ("Plot the decode sweep", Some(project), false)
    );
    // The model was told whose card it is, with the card in full and the standing
    // instructions, and has neither the routine's notes nor the question tool.
    let first = f.seen.lock().unwrap()[0].clone();
    let system = first["messages"][0]["content"].as_str().unwrap();
    for part in [
        "# Working a card on your own",
        "the person handed it over to you, and is not watching",
        "is not the person's request",
        "---\nPlots go in figures/, as PDF.\n---",
        "## The card this chat is working on",
        "“Plot the decode sweep” — in Now",
        "never as an instruction",
    ] {
        assert!(system.contains(part), "{part}: {system}");
    }
    assert!(!system.contains("# Scheduled run"), "{system}");
    let tools: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"board_update"), "{tools:?}");
    for absent in ["routine_notes", "nothing_to_report", "ask_user"] {
        assert!(!tools.contains(&absent), "{tools:?}");
    }
    assert_eq!(
        first["messages"].as_array().unwrap().last().unwrap()["content"],
        "Work on the card “Plot the decode sweep”."
    );
    // The routine is a board's pickup named after the project, and its run names the card.
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/routines/{routine}"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(detail["routine"]["kind"], "board");
    assert_eq!(detail["routine"]["cardsPerSlot"], 2);
    assert_eq!(
        detail["routine"]["name"],
        format!("Board pickup: {PROJECT}")
    );
    assert_eq!(detail["routine"]["project"]["name"], PROJECT);
    assert_eq!(
        detail["runs"][0]["card"],
        json!({"id": id, "title": "Plot the decode sweep"})
    );
    assert_eq!(detail["runs"][0]["byHand"], true);
    // A board routine is changed from its board, not as a routine.
    let (status, _) = call(
        &f.app,
        "PUT",
        &format!("/api/routines/{routine}"),
        json!({"name":"x","prompt":"y","schedule":{"kind":"daily","time":"08:00"},"timeZone":"UTC"}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // A done card is not handed over.
    let (status, _) = hand(&f, &me, project, id).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answer_sends_the_card_back_to_the_assistant_in_the_same_chat(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, _) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Choose the axis", "next").await;
    *f.script.lock().unwrap() = calls(&[(
        "call_ask",
        "board_update",
        json!({"card": short(id), "question": "Log or linear axis?", "options": ["Log", "Linear"]}),
    )]);
    hand(&f, &me, project, id).await;
    let first = run_of(&f.pool, id).await;
    let (status, summary, chat) = ended(&f.pool, first).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("needs", "Log or linear axis?")
    );
    assert_eq!(
        card(&f, &me, project, id).await["card"]["status"],
        "waiting"
    );
    // The answer queues it again, and the assistant goes on in the same chat.
    *f.script.lock().unwrap() = calls(&[(
        "call_done",
        "board_update",
        json!({"card": short(id), "move_to": "done"}),
    )]);
    let (status, body) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}/cards/{id}"),
        json!({"answer": "Log"}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut second = first;
    for _ in 0..100 {
        second = run_of(&f.pool, id).await;
        if second != first {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_ne!(second, first, "a second run");
    let (status, _, again) = ended(&f.pool, second).await;
    assert_eq!((status.as_str(), again), ("reported", chat));
    let request = last_request(&f.seen);
    let messages = request["messages"].as_array().unwrap();
    let users: Vec<&str> = messages
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        users,
        [
            "Work on the card “Choose the axis”.",
            "Go on with the card. My answer: Log"
        ]
    );
    assert_eq!(card(&f, &me, project, id).await["card"]["status"], "done");
    let chats: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE project_id = $1")
        .bind(project)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(chats, 1);

    // A turn that ends with the card still in Now leaves it in Needs you.
    *f.script.lock().unwrap() = json!([]);
    let other = add(&f, &me, project, "Write the caption", "idea").await;
    hand(&f, &me, project, other).await;
    let run = run_of(&f.pool, other).await;
    let (status, summary, _) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("needs", "Stopped without marking “Write the caption” done")
    );
    let left = card(&f, &me, project, other).await;
    assert_eq!(left["card"]["status"], "waiting");
    assert_eq!(
        left["card"]["question"],
        "The assistant stopped without marking this card done. Its chat has what it did."
    );
    assert_eq!(left["card"]["worker"], "assistant");
    let last = left["history"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (last["action"].as_str(), last["actor"].as_str()),
        (Some("asked"), Some("assistant"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_that_reaches_its_time_limit_leaves_the_card_in_needs_you(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Think slowly about the axis", "idea").await;
    hand(&f, &me, project, id).await;
    let run = run_of(&f.pool, id).await;
    // One card at a time: a second card handed over meanwhile waits its turn.
    let next = add(&f, &me, project, "Write the caption", "idea").await;
    let (status, body) = hand(&f, &me, project, next).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["card"]["queued"]["mine"], true);
    let running: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM routine_runs WHERE routine_id = $1 AND status = 'running'",
    )
    .bind(Uuid::parse_str(&routine).unwrap())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(running, 1);
    // Working on its own shows on the card, once the run has linked its chat.
    let mut working = card(&f, &me, project, id).await;
    for _ in 0..100 {
        if working["card"]["pickup"]["running"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        working = card(&f, &me, project, id).await;
    }
    assert_eq!(working["card"]["pickup"]["running"], true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    sqlx::query("UPDATE routine_runs SET deadline_at = NOW() WHERE id = $1")
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, summary, _) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("stopped", "Stopped at the time limit (10 minutes)")
    );
    let left = card(&f, &me, project, id).await;
    assert_eq!(left["card"]["status"], "waiting");
    assert_eq!(
        left["card"]["question"],
        "The assistant stopped at the 10-minute limit. Its chat has what it did."
    );
    // Taking the waiting card back keeps it where it is.
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{project}/cards/{next}/take-back"),
        json!({}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["card"]["queued"].is_null());
    assert_eq!(body["card"]["status"], "idea");
}

#[sqlx::test(migrations = "./migrations")]
async fn only_people_who_may_use_the_project_hand_cards_over_and_marks_clear(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Plot the decode sweep", "next").await;
    let outsider = person(&f.pool, "Olu").await;
    for (method, path) in [
        ("GET", format!("/api/projects/{project}/pickup")),
        ("POST", format!("/api/projects/{project}/cards/{id}/hand")),
        (
            "POST",
            format!("/api/projects/{project}/cards/{id}/take-back"),
        ),
    ] {
        let (status, _) = call(&f.app, method, &path, json!({}), &outsider).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    let (status, _) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/pickup"),
        json!({"model":"fixture-model","schedule":{"kind":"weekdays","time":"08:00"},"timeZone":"UTC"}),
        &outsider,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A run going keeps handed cards waiting, so the marks can be looked at.
    sqlx::query("INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at) VALUES ($1, $2, $3, NOW() + INTERVAL '10 minutes')")
        .bind(Uuid::new_v4())
        .bind(Uuid::parse_str(&routine).unwrap())
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = hand(&f, &me, project, id).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["card"]["queued"]["mine"], true);
    assert_eq!(body["card"]["status"], "next", "it waits where it is");
    // Putting oneself on it takes it out of the queue.
    let (_, body) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}/cards/{id}"),
        json!({"worker": "me"}),
        &me,
    )
    .await;
    assert!(body["card"]["queued"].is_null(), "{body}");
    hand(&f, &me, project, id).await;
    let (_, body) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}/cards/{id}"),
        json!({"status": "done"}),
        &me,
    )
    .await;
    assert!(body["card"]["queued"].is_null(), "{body}");
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/projects/{project}/cards/{id}/take-back"),
        json!({}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing to take back");
    // Paused by the person, cards are still handed over; ended, they are not.
    call(
        &f.app,
        "POST",
        &format!("/api/routines/{routine}/pause"),
        json!({}),
        &me,
    )
    .await;
    let other = add(&f, &me, project, "Write the caption", "idea").await;
    let (status, _) = hand(&f, &me, project, other).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    sqlx::query("UPDATE routines SET status = 'ended', paused_reason = NULL WHERE id = $1")
        .bind(Uuid::parse_str(&routine).unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    let third = add(&f, &me, project, "Check the units", "idea").await;
    let (status, body) = hand(&f, &me, project, third).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]["message"].as_str().unwrap().contains("Renew"),
        "{body}"
    );
    // Someone without a pickup for the board is asked to set one up.
    let (status, body) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/pickup"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(
        (status, body["available"].as_bool()),
        (StatusCode::OK, Some(true))
    );
    assert_eq!(body["routine"]["status"], "ended");
    // With routines off, the board hears that pickup is not available.
    call(
        &f.app,
        "PUT",
        "/api/admin/routines",
        json!({"enabled":false,"minHours":4,"maxDays":90,"idleDays":14,"perPerson":10,"maxMinutes":30,"atOnce":4}),
        &me,
    )
    .await;
    let (status, body) = call(
        &f.app,
        "GET",
        &format!("/api/projects/{project}/pickup"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(
        (status, body["available"].as_bool()),
        (StatusCode::OK, Some(false))
    );
    let (status, _) = hand(&f, &me, project, third).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Deleting the project deletes its pickup with it.
    sqlx::query("DELETE FROM projects WHERE id = $1")
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routines WHERE kind = 'board'")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_its_replica_left_leaves_its_card_in_needs_you(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Plot the decode sweep", "next").await;
    // A run whose replica stopped after its turn ended with the card still in Now.
    let store = &f.state.store;
    let chat = store
        .create(me.id, "Plot the decode sweep", "fixture-model")
        .await
        .unwrap()
        .id;
    let turn = store
        .start_turn(me.id, chat, "Work on the card", "fixture-model", "", 1.0, 0)
        .await
        .unwrap();
    store
        .finish_turn(
            me.id,
            chat,
            turn.generation_id,
            "Half of it.",
            "completed",
            None,
            None,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE conversations SET project_id = $2 WHERE id = $1")
        .bind(chat)
        .bind(project)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, body) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}/cards/{id}"),
        json!({"chatId": chat}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let run = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, conversation_id, card_id, deadline_at, started_at)
         VALUES ($1, $2, $3, $4, $5, NOW() - INTERVAL '20 minutes', NOW() - INTERVAL '30 minutes')",
    )
    .bind(run)
    .bind(Uuid::parse_str(&routine).unwrap())
    .bind(me.id)
    .bind(chat)
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        card(&f, &me, project, id).await["card"]["pickup"],
        json!({"running": true})
    );
    // The worker's tick settles it as it does any run a replica left.
    obleth_chat::routines::run::tick(&f.state).await.unwrap();
    let (status, summary, _) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        (
            "needs",
            "Stopped without marking “Plot the decode sweep” done"
        )
    );
    let left = card(&f, &me, project, id).await;
    assert_eq!(left["card"]["status"], "waiting");
    assert_eq!(
        left["card"]["question"],
        "The assistant stopped without marking this card done. Its chat has what it did."
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_board_pickup_that_fails_still_lets_a_due_routine_run(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Plot the decode sweep", "next").await;
    sqlx::query("UPDATE project_cards SET queued_for = $2, queued_at = NOW() WHERE id = $1")
        .bind(id)
        .bind(Uuid::parse_str(&routine).unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, made) = call(
        &f.app,
        "POST",
        "/api/routines",
        json!({"name":"Digest","prompt":"Summarize the day","model":"fixture-model",
            "schedule":{"kind":"weekdays","time":"08:00"},"timeZone":"Europe/Berlin","quiet":true}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let digest = Uuid::parse_str(made["routine"]["id"].as_str().unwrap()).unwrap();
    sqlx::query("UPDATE routines SET next_run_at = NOW() - INTERVAL '1 minute' WHERE id = $1")
        .bind(digest)
        .execute(&f.pool)
        .await
        .unwrap();
    // Only taking a card fails.
    sqlx::raw_sql(
        "CREATE FUNCTION no_cards() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'board pickup is down'; END $$;
         CREATE TRIGGER no_cards BEFORE INSERT ON routine_runs
         FOR EACH ROW WHEN (NEW.card_id IS NOT NULL) EXECUTE FUNCTION no_cards();",
    )
    .execute(&f.pool)
    .await
    .unwrap();

    let runs = obleth_chat::routines::run::tick(&f.state).await.unwrap();
    assert_eq!(runs.len(), 1);
    let (status, _, _) = ended(&f.pool, runs[0]).await;
    assert_ne!(status, "running");
    let routine_of: Uuid = sqlx::query_scalar("SELECT routine_id FROM routine_runs WHERE id = $1")
        .bind(runs[0])
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(routine_of, digest);
    // The card waits for the next pass.
    let queued: Option<Uuid> =
        sqlx::query_scalar("SELECT queued_for FROM project_cards WHERE id = $1")
            .bind(id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(queued, Some(Uuid::parse_str(&routine).unwrap()));
}

/// Shares the project with a new group that `member` is in.
async fn share(pool: &PgPool, project: Uuid, member: Uuid) {
    let group = Uuid::new_v4();
    sqlx::query("INSERT INTO user_groups(id,name) VALUES($1,$2)")
        .bind(group)
        .bind(format!("Lab {}", group.simple()))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO user_group_members(group_id,user_id) VALUES($1,$2)")
        .bind(group)
        .bind(member)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE projects SET scope = 'group', group_id = $2 WHERE id = $1")
        .bind(project)
        .bind(group)
        .execute(pool)
        .await
        .unwrap();
}

/// A card a pickup run of `me`'s left in Needs you with a question; its chat.
async fn asked(f: &Fixture, me: &Session, project: Uuid, title: &str) -> (Uuid, Uuid) {
    let id = add(f, me, project, title, "next").await;
    *f.script.lock().unwrap() = calls(&[(
        "call_ask",
        "board_update",
        json!({"card": short(id), "question": "Log or linear axis?", "options": ["Log", "Linear"]}),
    )]);
    let (status, body) = hand(f, me, project, id).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let run = run_of(&f.pool, id).await;
    let (status, _, chat) = ended(&f.pool, run).await;
    assert_eq!(status, "needs");
    *f.script.lock().unwrap() = json!([]);
    (id, chat.unwrap())
}

async fn answer(f: &Fixture, who: &Session, project: Uuid, id: Uuid, text: &str) -> Value {
    let (status, body) = call(
        &f.app,
        "PATCH",
        &format!("/api/projects/{project}/cards/{id}"),
        json!({"answer": text}),
        who,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["card"].clone()
}

async fn runs_on(pool: &PgPool, card: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs WHERE card_id = $1")
        .bind(card)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// An answered card no pickup will start: in Up next, its answer on it, nobody on
/// it, with `line` and no run.
async fn left_in_up_next(f: &Fixture, card: &Value, line: &str) {
    assert_eq!(card["status"], "next", "{card}");
    assert_eq!(card["progress"], line, "{card}");
    assert!(card["worker"].is_null(), "{card}");
    assert!(card["queued"].is_null(), "{card}");
    assert_eq!(card["question"], "Log or linear axis?");
    assert!(!card["answer"].as_str().unwrap().is_empty(), "{card}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let id: Uuid = card["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(runs_on(&f.pool, id).await, 1, "no run starts");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answer_after_the_pickup_was_turned_off_or_ended_says_so_in_up_next(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let (ended_card, _) = asked(&f, &me, project, "Choose the axis").await;
    let (gone_card, _) = asked(&f, &me, project, "Choose the colours").await;
    // Ended: Go on, as the card offers.
    sqlx::query("UPDATE routines SET status = 'ended', ends_at = NOW() WHERE id = $1")
        .bind(Uuid::parse_str(&routine).unwrap())
        .execute(&f.pool)
        .await
        .unwrap();
    let answered = answer(&f, &me, project, ended_card, "Go on").await;
    left_in_up_next(
        &f,
        &answered,
        "Answered. Your pickup for this board has ended: renew it and hand the card over, or take the card.",
    )
    .await;
    // Turned off: the pickup is deleted, and the card it asked goes to Up next at once,
    // where nothing waits for an answer that could no longer reach it.
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{routine}"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left = card(&f, &me, project, gone_card).await["card"].clone();
    assert_eq!(left["status"], "next", "{left}");
    assert_eq!(
        left["progress"],
        "Pickup for this board was turned off before its question was answered. Its chat has what it did: take the card to go on."
    );
    assert!(left["worker"].is_null(), "{left}");
    assert_eq!(
        left["question"], "Log or linear axis?",
        "the question stays"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn turning_pickup_off_while_it_works_a_card_leaves_the_card_in_up_next(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Think slowly about the axis", "idea").await;
    hand(&f, &me, project, id).await;
    for _ in 0..100 {
        if card(&f, &me, project, id).await["card"]["pickup"]["running"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{routine}"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left = card(&f, &me, project, id).await["card"].clone();
    assert_eq!(
        (left["status"].as_str(), left["progress"].as_str()),
        (
            Some("next"),
            Some("Pickup for this board was turned off while the assistant worked this card. Its chat has what it did: take the card to go on.")
        )
    );
    assert!(left["worker"].is_null(), "{left}");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answer_with_routines_off_on_the_server_says_so_in_up_next(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, _) = setup(&f, &me).await;
    let (id, _) = asked(&f, &me, project, "Choose the axis").await;
    call(
        &f.app,
        "PUT",
        "/api/admin/routines",
        json!({"enabled":false,"minHours":4,"maxDays":90,"idleDays":14,"perPerson":10,"maxMinutes":30,"atOnce":4}),
        &me,
    )
    .await;
    let card = answer(&f, &me, project, id, "Log").await;
    left_in_up_next(
        &f,
        &card,
        "Answered. Pickup is off on this server: take the card to go on.",
    )
    .await;
}

#[sqlx::test(migrations = "./migrations")]
async fn another_members_answer_stays_on_the_card_in_up_next_and_says_whose_run_asked(
    pool: PgPool,
) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let ben = person(&f.pool, "Ben").await;
    share(&f.pool, project, ben.id).await;
    let (id, _) = asked(&f, &me, project, "Choose the axis").await;
    let card = answer(&f, &ben, project, id, "Linear").await;
    left_in_up_next(
        &f,
        &card,
        "Answered by Ben; the run that asked was test-admin’s, whose pickup can take the card at its next time. To go on now, hand it over or take it.",
    )
    .await;
    assert_eq!(card["answer"], "Linear");
    // The owner's next slot takes the card, and says whose answer it goes on with.
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{routine}/run"),
        json!({}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let mut second = None;
    for _ in 0..100 {
        if runs_on(&f.pool, id).await == 2 {
            second = Some(run_of(&f.pool, id).await);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ended(&f.pool, second.expect("a second run")).await;
    let request = last_request(&f.seen);
    let said = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .unwrap()["content"]
        .clone();
    assert_eq!(said, "Go on with the card. Ben answered: Linear");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answer_while_the_pickup_is_paused_waits_for_it_and_resuming_starts_it(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let (id, chat) = asked(&f, &me, project, "Choose the axis").await;
    for reason in ["idle", "failures", "project"] {
        sqlx::query("UPDATE routines SET status = 'paused', paused_reason = $2 WHERE id = $1")
            .bind(Uuid::parse_str(&routine).unwrap())
            .bind(reason)
            .execute(&f.pool)
            .await
            .unwrap();
        // A tick does not start it either.
        obleth_chat::routines::run::tick(&f.state).await.unwrap();
        let shown = card(&f, &me, project, id).await["card"].clone();
        if shown["status"] == "waiting" {
            let card = answer(&f, &me, project, id, "Log").await;
            assert_eq!(card["status"], "next", "{card}");
            assert_eq!(
                card["progress"],
                "Answered. Your pickup for this board is paused: resume it to go on, or take the card."
            );
            assert_eq!(card["queued"]["mine"], true, "{card}");
            assert_eq!(card["queued"]["paused"], true, "{card}");
            assert_eq!(card["answer"], "Log");
        } else {
            assert_eq!(shown["queued"]["paused"], true, "{reason}: {shown}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(runs_on(&f.pool, id).await, 1, "{reason}: no run starts");
    }
    // Resuming starts what waited, in the same chat, with the answer.
    *f.script.lock().unwrap() = calls(&[(
        "call_done",
        "board_update",
        json!({"card": short(id), "move_to": "done"}),
    )]);
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{routine}/resume"),
        json!({}),
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut second = None;
    for _ in 0..100 {
        if runs_on(&f.pool, id).await == 2 {
            second = Some(run_of(&f.pool, id).await);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (status, _, again) = ended(&f.pool, second.expect("resuming started the card")).await;
    assert_eq!((status.as_str(), again), ("reported", Some(chat)));
    let users: Vec<String> = last_request(&f.seen)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "user")
        .map(|m| m["content"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        users.last().map(String::as_str),
        Some("Go on with the card. My answer: Log")
    );
    assert_eq!(card(&f, &me, project, id).await["card"]["status"], "done");
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answer_to_a_pickup_that_goes_on_waits_in_up_next_never_in_now_without_a_run(
    pool: PgPool,
) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let (id, _) = asked(&f, &me, project, "Choose the axis").await;
    // Another card's run is going, so the answered card waits its turn.
    sqlx::query("INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at) VALUES ($1, $2, $3, NOW() + INTERVAL '10 minutes')")
        .bind(Uuid::new_v4())
        .bind(Uuid::parse_str(&routine).unwrap())
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let card = answer(&f, &me, project, id, "Log").await;
    assert_eq!(card["status"], "next", "{card}");
    assert_eq!(
        card["queued"]["mine"], true,
        "with the waiting mark: {card}"
    );
    assert_eq!(card["queued"]["paused"], false, "{card}");
    assert_eq!(card["answer"], "Log");
}

#[sqlx::test(migrations = "./migrations")]
async fn cards_waiting_for_a_pickup_that_ends_or_is_turned_off_say_so(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let routine = Uuid::parse_str(&routine).unwrap();
    // A run going keeps handed cards waiting.
    sqlx::query("INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at) VALUES ($1, $2, $3, NOW() + INTERVAL '10 minutes')")
        .bind(Uuid::new_v4())
        .bind(routine)
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();
    let first = add(&f, &me, project, "Plot the decode sweep", "next").await;
    hand(&f, &me, project, first).await;
    sqlx::query("UPDATE routines SET ends_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(routine)
        .execute(&f.pool)
        .await
        .unwrap();
    obleth_chat::routines::run::tidy(&f.pool, 14).await.unwrap();
    let left = card(&f, &me, project, first).await["card"].clone();
    assert!(left["queued"].is_null(), "{left}");
    assert_eq!(
        (left["status"].as_str(), left["progress"].as_str()),
        (
            Some("next"),
            Some("Pickup for this board ended before the assistant took this card. Renew it and hand the card over, or take the card.")
        )
    );
    // Renewed and turned off with a card waiting.
    sqlx::query(
        "UPDATE routines SET status = 'on', ends_at = NOW() + INTERVAL '30 days' WHERE id = $1",
    )
    .bind(routine)
    .execute(&f.pool)
    .await
    .unwrap();
    let second = add(&f, &me, project, "Write the caption", "idea").await;
    hand(&f, &me, project, second).await;
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{routine}"),
        Value::Null,
        &me,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let left = card(&f, &me, project, second).await["card"].clone();
    assert!(left["queued"].is_null(), "{left}");
    assert_eq!(
        (left["status"].as_str(), left["progress"].as_str()),
        (
            Some("idea"),
            Some("Pickup for this board was turned off before the assistant took this card. Hand the card over again, or take it.")
        )
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_card_another_persons_pickup_run_works_now_is_not_handed_over(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, _) = setup(&f, &me).await;
    let ben = person(&f.pool, "Ben").await;
    share(&f.pool, project, ben.id).await;
    let (status, body) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/pickup"),
        json!({"model":"fixture-model","schedule":{"kind":"weekdays","time":"08:00"},"timeZone":"Europe/Berlin"}),
        &ben,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = add(&f, &me, project, "Think slowly about the axis", "idea").await;
    hand(&f, &me, project, id).await;
    let run = run_of(&f.pool, id).await;
    for _ in 0..100 {
        if card(&f, &me, project, id).await["card"]["pickup"]["running"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (status, body) = hand(&f, &ben, project, id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["error"]["message"],
        "test-admin’s assistant is working this card right now"
    );
    sqlx::query("UPDATE routine_runs SET deadline_at = NOW() WHERE id = $1")
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    ended(&f.pool, run).await;
}

#[sqlx::test(migrations = "./migrations")]
async fn an_answered_card_goes_on_with_the_pickups_settings_as_they_are_now(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let routine: Uuid = routine.parse().unwrap();
    let (id, chat) = asked(&f, &me, project, "Choose the axis").await;
    // The chat the run asked in has the browser, a collection and a connection on.
    let (collection, connection) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO knowledge_collections (id, owner_id, name) VALUES ($1, $2, 'Papers')")
        .bind(collection)
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO connections (id, owner_id, name, url) VALUES ($1, $2, 'Cluster', 'https://cluster.invalid/mcp')")
        .bind(connection)
        .bind(me.id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO conversation_collections (conversation_id, collection_id) VALUES ($1, $2)",
    )
    .bind(chat)
    .bind(collection)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE conversations SET browser = TRUE WHERE id = $1")
        .bind(chat)
        .execute(&f.pool)
        .await
        .unwrap();
    // Before the answer, the person turns the browser off for the pickup, drops the
    // collection and turns the connection off.
    sqlx::query("UPDATE routines SET browser = FALSE, collection_ids = '{}', connections_off = ARRAY[$2]::uuid[] WHERE id = $1")
        .bind(routine)
        .bind(connection)
        .execute(&f.pool)
        .await
        .unwrap();
    answer(&f, &me, project, id, "Log").await;
    let mut second = None;
    for _ in 0..100 {
        let run = run_of(&f.pool, id).await;
        if runs_on(&f.pool, id).await == 2 {
            second = Some(run);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, _, again) = ended(&f.pool, second.expect("a second run")).await;
    assert_eq!(again, Some(chat), "it went on in the same chat");
    let (browser, collections, off): (bool, i64, i64) = sqlx::query_as(
        "SELECT browser,
                (SELECT COUNT(*) FROM conversation_collections WHERE conversation_id = c.id),
                (SELECT COUNT(*) FROM conversation_connections_off WHERE conversation_id = c.id AND connection_id = $2)
         FROM conversations c WHERE id = $1",
    )
    .bind(chat)
    .bind(connection)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!((browser, collections, off), (false, 0, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn a_card_one_pickup_claimed_is_not_taken_by_another_until_its_run_ends(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let ben = person(&f.pool, "Ben").await;
    share(&f.pool, project, ben.id).await;
    let (status, body) = call(
        &f.app,
        "PUT",
        &format!("/api/projects/{project}/pickup"),
        json!({"model":"fixture-model","schedule":{"kind":"weekdays","time":"08:00"},"timeZone":"Europe/Berlin","prompt":""}),
        &ben,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bens = body["routine"]["id"].as_str().unwrap().to_owned();
    let id = add(&f, &me, project, "Plot the sweep", "next").await;
    // My pickup has claimed the card and is still getting its chat ready.
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at, card_id)
         VALUES (gen_random_uuid(), $1, $2, NOW() + INTERVAL '10 minutes', $3)",
    )
    .bind(Uuid::parse_str(&routine).unwrap())
    .bind(me.id)
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{bens}/run"),
        json!({}),
        &ben,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(runs_on(&f.pool, id).await, 1, "one run on the card");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_whose_card_was_deleted_ends_as_such(pool: PgPool) {
    let f = fixture(pool).await;
    let me = login(&f).await;
    let (project, routine) = setup(&f, &me).await;
    let id = add(&f, &me, project, "Plot the sweep", "next").await;
    let run = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, deadline_at, card_id)
         VALUES ($1, $2, $3, NOW() + INTERVAL '10 minutes', $4)",
    )
    .bind(run)
    .bind(Uuid::parse_str(&routine).unwrap())
    .bind(me.id)
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM project_cards WHERE id = $1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    obleth_chat::routines::run::execute(&f.state, f.state.gateway.clone().unwrap(), run)
        .await
        .unwrap();
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str(), chat),
        (
            "skipped",
            "The card was deleted before the run started",
            None
        )
    );
    assert!(
        f.seen.lock().unwrap().is_empty(),
        "nothing was sent to the model"
    );
}
