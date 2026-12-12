//! Routines end to end: a scripted gateway, a mock MCP server with a read-only tool,
//! a tool that only adds and one that may destroy, and runs started with Run now.
//! Requires a disposable DATABASE_URL.
use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    response::{sse::Event, IntoResponse, Response, Sse},
    routing::{get, post},
    Json, Router,
};
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    connections::Connections,
    gateway::Gateway,
    router,
    sandbox::{SandboxConfig, Sandboxes},
    AppState,
};
use rsa::{pkcs8::EncodePrivateKey, RsaPrivateKey};
use serde_json::{json, Value};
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
const TOKEN: &str = "fixture-mcp-token";

type Seen = Arc<Mutex<Vec<Value>>>;
/// The tool calls the scripted gateway makes in its first round.
type Script = Arc<Mutex<Value>>;

/// An MCP server: lookup only reads, add_note only adds (its server says it never
/// destroys), submit_job says nothing, so it may destroy.
async fn mcp(
    axum::extract::State(seen): axum::extract::State<Seen>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {TOKEN}"))
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    seen.lock().unwrap().push(message.clone());
    let id = message["id"].clone();
    match message["method"].as_str().unwrap_or("") {
        "initialize" => (
            [("mcp-session-id", "fixture-session")],
            Json(json!({"jsonrpc":"2.0","id":id,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture"}}})),
        )
            .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => Json(json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
            {"name":"lookup","description":"Look up a job","inputSchema":{"type":"object","properties":{"job":{"type":"string"}}},"annotations":{"readOnlyHint":true}},
            {"name":"add_note","description":"Add a note","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}},"annotations":{"destructiveHint":false}},
            {"name":"submit_job","description":"Submit a job","inputSchema":{"type":"object","properties":{"script":{"type":"string"}}}}
        ]}}))
        .into_response(),
        "tools/call" => {
            let name = message["params"]["name"].as_str().unwrap_or("").to_owned();
            Json(json!({"jsonrpc":"2.0","id":id,"result":{"content":[{"type":"text","text":format!("{name} ran")}]}})).into_response()
        }
        _ => Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown method"}})).into_response(),
    }
}

/// Calls the scripted tools, then reports what they returned. A message that says
/// "slowly" waits a minute before answering.
async fn chat(
    axum::extract::State((seen, script)): axum::extract::State<(Seen, Script)>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    seen.lock().unwrap().push(body.clone());
    let messages = body["messages"].as_array().unwrap();
    let results: Vec<String> = messages
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or("").to_owned())
        .collect();
    let slow = messages.iter().any(|m| {
        m["role"] == "user" && m["content"].as_str().is_some_and(|c| c.contains("slowly"))
    });
    let calls = script.lock().unwrap().clone();
    let stream = async_stream::stream! {
        if slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if results.is_empty() && calls.as_array().is_some_and(|c| !c.is_empty()) {
            yield Ok::<_, Infallible>(Event::default().data(json!({"choices":[{"delta":{"tool_calls":calls}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110}}).to_string()));
        } else {
            let text = if results.is_empty() { "Found two new papers.".to_owned() } else { format!("Done: {}", results.join(" | ")) };
            yield Ok(Event::default().data(json!({"choices":[{"delta":{"content":text}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":300,"completion_tokens":20,"total_tokens":320}}).to_string()));
        }
        yield Ok(Event::default().data("[DONE]"));
    };
    Sse::new(stream)
}

struct Fixture {
    app: Router,
    pool: PgPool,
    mcp_url: String,
    mcp_seen: Seen,
    gateway_seen: Seen,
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
    fixture_with(pool, false).await
}

/// `workspaces`: whether the person may have workspaces. Their Kubernetes API points
/// nowhere, so none starts.
async fn fixture_with(pool: PgPool, workspaces: bool) -> Fixture {
    let mcp_seen: Seen = Arc::default();
    let gateway_seen: Seen = Arc::default();
    let script: Script = Arc::new(Mutex::new(json!([])));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mocks = Router::new()
        .route("/mcp", post(mcp).with_state(mcp_seen.clone()))
        .route(
            "/v1/models",
            get(|| async { Json(json!({"data":[{"id":"fixture-model"}]})) }),
        )
        .route(
            "/v1/chat/completions",
            post(chat).with_state((gateway_seen.clone(), script.clone())),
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
    // The mock listens on loopback, so private addresses are allowed here.
    state.connections = Some(Connections::new(pool.clone(), pem.as_bytes(), true).unwrap());
    if workspaces {
        let ca = std::env::temp_dir().join("obleth-routines-test-ca.pem");
        std::fs::write(&ca, "").unwrap();
        let token = std::env::temp_dir().join("obleth-routines-test-token");
        std::fs::write(&token, "fixture-kube-token").unwrap();
        std::env::set_var("OBLETH_CHAT_KUBE_API", "https://127.0.0.1:9");
        std::env::set_var("OBLETH_CHAT_KUBE_CA_FILE", &ca);
        std::env::set_var("OBLETH_CHAT_KUBE_TOKEN_FILE", &token);
        let config = SandboxConfig {
            namespace: "nowhere".into(),
            image: "example.invalid/none".into(),
            runtime_class: None,
            storage_class: None,
            storage: "1Gi".into(),
            disk_limit: 1 << 30,
            cpu_limit: "1".into(),
            memory_limit: "1Gi".into(),
            everyone: false,
            slots: 8,
            preview_domain: None,
            preview_suffix: String::new(),
            preview_scheme: "http".into(),
            chat_origin: ORIGIN.into(),
            idle: Duration::from_secs(3600),
            retention: None,
        };
        state.sandboxes = Some(Sandboxes::new(config, pool.clone()).unwrap());
    }
    Fixture {
        app: router(state, "branding".into()),
        pool,
        mcp_url: format!("http://{address}/mcp"),
        mcp_seen,
        gateway_seen,
        script,
    }
}

fn req(method: &str, path: &str, body: Value, session: &(String, String)) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", &session.0)
        .header("x-csrf-token", &session.1)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn call(
    app: &Router,
    method: &str,
    path: &str,
    body: Value,
    session: &(String, String),
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(req(method, path, body, session))
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn login(app: &Router) -> (String, String) {
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/auth/login",
            json!({"username":"test-admin","password":PASSWORD}),
            &(String::new(), String::new()),
        ))
        .await
        .unwrap();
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
    (cookie, body["csrfToken"].as_str().unwrap().to_owned())
}

/// Turns routines on, as an administrator does.
async fn turn_on(f: &Fixture, admin: &(String, String)) {
    let (status, body) = call(
        &f.app,
        "PUT",
        "/api/admin/routines",
        json!({"enabled":true,"minHours":4,"maxDays":90,"idleDays":14,"perPerson":10,"maxMinutes":30,"atOnce":4}),
        admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

async fn make(f: &Fixture, session: &(String, String), body: Value) -> String {
    let (status, made) = call(&f.app, "POST", "/api/routines", body, session).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    made["routine"]["id"].as_str().unwrap().to_owned()
}

fn routine(name: &str, prompt: &str, quiet: bool) -> Value {
    json!({"name":name,"prompt":prompt,"model":"fixture-model","schedule":{"kind":"weekdays","time":"08:00"},
        "timeZone":"Europe/Berlin","quiet":quiet})
}

/// Run now, and the run it started.
async fn run_now(f: &Fixture, session: &(String, String), id: &str) -> Uuid {
    let (status, body) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{id}/run"),
        json!({}),
        session,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    sqlx::query_scalar(
        "SELECT id FROM routine_runs WHERE routine_id = $1 ORDER BY started_at DESC LIMIT 1",
    )
    .bind(Uuid::parse_str(id).unwrap())
    .fetch_one(&f.pool)
    .await
    .unwrap()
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

async fn pending(pool: &PgPool) -> (String, Option<Uuid>) {
    for _ in 0..100 {
        let found: Option<(String, Option<Uuid>)> =
            sqlx::query_as("SELECT call_id, routine_id FROM tool_approvals WHERE decision IS NULL")
                .fetch_optional(pool)
                .await
                .unwrap();
        if let Some(found) = found {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no tool call waited for approval");
}

fn tool_calls(seen: &Seen) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|m| m["method"] == "tools/call")
        .map(|m| m["params"]["name"].as_str().unwrap().to_owned())
        .collect()
}

async fn badge(f: &Fixture, session: &(String, String)) -> i64 {
    let (status, body) = call(&f.app, "GET", "/api/routines/badge", Value::Null, session).await;
    assert_eq!(status, StatusCode::OK);
    body["count"].as_i64().unwrap()
}

async fn archived(pool: &PgPool, chat: Uuid) -> bool {
    sqlx::query_scalar("SELECT archived FROM conversations WHERE id = $1")
        .bind(chat)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn routines_are_off_until_an_administrator_turns_them_on(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    let (status, body) = call(&f.app, "GET", "/api/routines", Value::Null, &admin).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "feature_off", "{body}");
    let (_, caps) = call(&f.app, "GET", "/api/capabilities", Value::Null, &admin).await;
    assert_eq!(caps["features"]["routines"], false);
    assert_eq!(badge(&f, &admin).await, 0);
    turn_on(&f, &admin).await;
    let (_, caps) = call(&f.app, "GET", "/api/capabilities", Value::Null, &admin).await;
    assert_eq!(caps["features"]["routines"], true);
    // What a person saves is checked.
    let mut bad = routine("Zone", "Check", false);
    bad["timeZone"] = json!("Mars/Olympus");
    let (status, body) = call(&f.app, "POST", "/api/routines", bad, &admin).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let mut far = routine("Far", "Check", false);
    far["endsOn"] = json!((chrono::Utc::now() + chrono::Duration::days(120)).date_naive());
    let (status, body) = call(&f.app, "POST", "/api/routines", far, &admin).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("90 days"),
        "{body}"
    );
    let mut model = routine("Model", "Check", false);
    model["model"] = json!("not-a-model");
    let (status, _) = call(&f.app, "POST", "/api/routines", model, &admin).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // A good one is on, ends in 30 days, and runs at its next weekday slot.
    let id = make(&f, &admin, routine("Queue check", "Check my queue", false)).await;
    let (_, list) = call(&f.app, "GET", "/api/routines", Value::Null, &admin).await;
    let r = &list["routines"][0];
    assert_eq!(
        (r["id"].as_str(), r["status"].as_str()),
        (Some(id.as_str()), Some("on"))
    );
    assert_eq!(
        r["schedule"],
        json!({"kind":"weekdays","time":"08:00","weekday":null,"everyHours":null})
    );
    assert_eq!(list["limits"]["defaultDays"], 30);
    let slot: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(r["nextSlotAt"].clone()).unwrap();
    let local = slot.with_timezone(&chrono::FixedOffset::east_opt(3600).unwrap());
    assert_eq!(
        local.format("%H:%M").to_string(),
        "08:00",
        "December in Berlin is UTC+1"
    );
    // Pause and resume, as the person does.
    let (_, paused) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{id}/pause"),
        json!({}),
        &admin,
    )
    .await;
    assert_eq!(
        (
            paused["routine"]["status"].as_str(),
            paused["routine"]["pausedReason"].as_str()
        ),
        (Some("paused"), Some("person"))
    );
    let (_, resumed) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{id}/resume"),
        json!({}),
        &admin,
    )
    .await;
    assert_eq!(resumed["routine"]["status"], "on");
    // Off again: nothing is listed and a run cannot start.
    let (status, _) = call(
        &f.app,
        "PUT",
        "/api/admin/routines",
        json!({"enabled":false,"minHours":4,"maxDays":90,"idleDays":14,"perPerson":10,"maxMinutes":30,"atOnce":4}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{id}/run"),
        json!({}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let audited: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE action = 'routines.update'")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(audited, 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_quiet_run_stays_out_of_sight_and_a_report_is_shown(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine(
            "New papers",
            "Look for new papers on sparse attention",
            true,
        ),
    )
    .await;
    // The model says there is nothing to report, and writes a reply anyway.
    *f.script.lock().unwrap() = calls(&[(
        "call_quiet",
        "nothing_to_report",
        json!({"reason":"No new papers since yesterday"}),
    )]);
    let run = run_now(&f, &admin, &id).await;
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("quiet", "No new papers since yesterday")
    );
    let chat = chat.unwrap();
    assert!(
        archived(&f.pool, chat).await,
        "a quiet run's chat stays out of the chat list"
    );
    assert_eq!(badge(&f, &admin).await, 0);
    let (_, chats) = call(&f.app, "GET", "/api/conversations", Value::Null, &admin).await;
    assert!(
        chats["conversations"].as_array().unwrap().is_empty(),
        "{chats}"
    );
    // Its chat opens from the routine's history.
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(detail["runs"][0]["conversationId"], json!(chat));
    let (status, opened) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{chat}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        opened["conversation"]["title"]
            .as_str()
            .unwrap()
            .starts_with("New papers · "),
        "{opened}"
    );
    // The model was told nobody watches, and offered its two tools.
    let first = f.gateway_seen.lock().unwrap()[0].clone();
    let system = first["messages"][0]["content"].as_str().unwrap().to_owned();
    assert!(
        system.contains("# Scheduled run") && system.contains("“New papers”"),
        "{system}"
    );
    assert!(
        system.contains("This is the routine's first run."),
        "{system}"
    );
    assert!(system.contains("call nothing_to_report"), "{system}");
    let tools: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert!(
        tools.contains(&"routine_notes") && tools.contains(&"nothing_to_report"),
        "{tools:?}"
    );
    assert_eq!(
        first["messages"].as_array().unwrap().last().unwrap()["content"],
        "Look for new papers on sparse attention"
    );

    // Without the call, the same routine reports, whatever the reply says.
    *f.script.lock().unwrap() = json!([]);
    let run = run_now(&f, &admin, &id).await;
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("reported", "Found two new papers.")
    );
    let chat = chat.unwrap();
    assert!(
        !archived(&f.pool, chat).await,
        "a report appears as a normal chat"
    );
    assert_eq!(badge(&f, &admin).await, 1);
    let system = f.gateway_seen.lock().unwrap().last().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(system.contains("(it had nothing to report)"), "{system}");
    // Opening its chat counts it as read.
    let (status, body) = call(
        &f.app,
        "POST",
        "/api/routines/opened",
        json!({"conversationId":chat}),
        &admin,
    )
    .await;
    assert_eq!((status, body["count"].as_i64()), (StatusCode::OK, Some(0)));
    assert_eq!(badge(&f, &admin).await, 0);
    // Deleting the routine keeps its runs' chats.
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{chat}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn notes_carry_from_one_run_to_the_next(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine("Watch the page", "Watch the release page", false),
    )
    .await;
    *f.script.lock().unwrap() = calls(&[(
        "call_notes",
        "routine_notes",
        json!({"text":"Last seen: v2.3.1"}),
    )]);
    let run = run_now(&f, &admin, &id).await;
    assert_eq!(ended(&f.pool, run).await.0, "reported");
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(detail["routine"]["notes"], "Last seen: v2.3.1");
    // Too long is refused, and the notes stay.
    *f.script.lock().unwrap() = calls(&[(
        "call_long",
        "routine_notes",
        json!({"text":"x".repeat(8_001)}),
    )]);
    let run = run_now(&f, &admin, &id).await;
    ended(&f.pool, run).await;
    let results: Vec<Value> = f.gateway_seen.lock().unwrap().last().unwrap()["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .cloned()
        .collect();
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("8,000 at most"),
        "{results:?}"
    );
    // The next run reads them in its system context.
    *f.script.lock().unwrap() = json!([]);
    let run = run_now(&f, &admin, &id).await;
    ended(&f.pool, run).await;
    let system = f.gateway_seen.lock().unwrap().last().unwrap()["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(system.contains("---\nLast seen: v2.3.1\n---"), "{system}");
    assert!(system.contains("The routine last ran on "), "{system}");
    // The person reads and edits them on the routine's page too.
    let (status, saved) = call(
        &f.app,
        "PUT",
        &format!("/api/routines/{id}/notes"),
        json!({"text":"Last seen: v2.4.0"}),
        &admin,
    )
    .await;
    assert_eq!(
        (status, saved["routine"]["notes"].as_str()),
        (StatusCode::OK, Some("Last seen: v2.4.0"))
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_routines_grants_skip_the_card_but_a_change_that_may_destroy_still_asks(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let (status, created) = call(
        &f.app,
        "POST",
        "/api/connections",
        json!({"name":"Fixture","url":f.mcp_url,"token":TOKEN}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let connection = created["id"].as_str().unwrap().to_owned();
    let id = make(
        &f,
        &admin,
        routine("Nightly", "Note the queue and resubmit what failed", false),
    )
    .await;
    for tool in ["add_note", "submit_job"] {
        let (status, body) = call(
            &f.app,
            "POST",
            &format!("/api/routines/{id}/grants"),
            json!({"connectionId":connection,"tool":tool}),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (_, detail) = call(
        &f.app,
        "GET",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(detail["grants"].as_array().unwrap().len(), 2);
    *f.script.lock().unwrap() = calls(&[
        ("call_note", "fixture__add_note", json!({"text":"queue ok"})),
        (
            "call_submit",
            "fixture__submit_job",
            json!({"script":"run.sh"}),
        ),
    ]);
    let run = run_now(&f, &admin, &id).await;
    // The grant let the note run unasked; submit_job may destroy, so it asks, and
    // its card does not offer the routine (it would ask again next time).
    let (call_id, offered) = pending(&f.pool).await;
    assert_eq!((call_id.as_str(), offered), ("call_submit", None));
    assert_eq!(tool_calls(&f.mcp_seen), ["add_note"]);
    let waiting: Value = sqlx::query_scalar("SELECT waiting FROM routine_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(waiting["label"], "Fixture · submit_job");
    assert_eq!(waiting["grantable"], false);
    // Nobody answers before the time limit: the run stops there and needs the person.
    sqlx::query("UPDATE routine_runs SET deadline_at = NOW() WHERE id = $1")
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("needs", "Needs your say: Fixture · submit_job")
    );
    assert_eq!(
        tool_calls(&f.mcp_seen),
        ["add_note"],
        "submit_job never ran"
    );
    assert_eq!(badge(&f, &admin).await, 1);
    let activity: Value = sqlx::query_scalar(
        "SELECT activity FROM messages WHERE conversation_id = $1 AND role = 'assistant'",
    )
    .bind(chat.unwrap())
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let step = activity
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "call_submit")
        .unwrap();
    assert_eq!(
        (step["unanswered"].as_bool(), step["detail"].as_str()),
        (Some(true), Some("The run stopped here for your say"))
    );
    assert!(step.get("routine").is_none());
    // Removing a grant puts its card back.
    let (status, detail) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{id}/grants"),
        json!({"connectionId":connection,"tool":"add_note"}),
        &admin,
    )
    .await;
    assert_eq!(
        (status, detail["grants"].as_array().unwrap().len()),
        (StatusCode::OK, 1)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_card_in_a_run_allows_the_tool_for_the_routine_from_now_on(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let (_, created) = call(
        &f.app,
        "POST",
        "/api/connections",
        json!({"name":"Fixture","url":f.mcp_url,"token":TOKEN}),
        &admin,
    )
    .await;
    let connection = created["id"].as_str().unwrap().to_owned();
    let id = make(
        &f,
        &admin,
        routine("Notes", "Add a note about the queue", false),
    )
    .await;
    *f.script.lock().unwrap() =
        calls(&[("call_note", "fixture__add_note", json!({"text":"queue ok"}))]);
    let run = run_now(&f, &admin, &id).await;
    let (call_id, offered) = pending(&f.pool).await;
    assert_eq!(
        (call_id.as_str(), offered.map(|r| r.to_string())),
        ("call_note", Some(id.clone()))
    );
    let chat: Uuid = sqlx::query_scalar("SELECT conversation_id FROM routine_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // The card says which routine, and what allowing it for the routine would grant.
    let activity: Value = sqlx::query_scalar(
        "SELECT activity FROM messages WHERE conversation_id = $1 AND role = 'assistant'",
    )
    .bind(chat)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    let card = activity
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "call_note")
        .unwrap();
    assert_eq!(
        card["routine"],
        json!({"id":id,"name":"Notes","connectionId":connection,"tool":"add_note"})
    );
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/conversations/{chat}/approvals"),
        json!({"callId":"call_note","generationId":approval_generation(&f.pool, "call_note").await,"decision":"allow","routine":true}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        ended(&f.pool, run).await.0,
        "reported",
        "answered in time, the run went on"
    );
    let granted: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT connection_id, tool_name FROM routine_grants")
            .fetch_all(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        granted,
        [(connection.parse().unwrap(), "add_note".to_owned())]
    );
    // The next run asks no more.
    let run = run_now(&f, &admin, &id).await;
    assert_eq!(ended(&f.pool, run).await.0, "reported");
    assert_eq!(tool_calls(&f.mcp_seen), ["add_note", "add_note"]);
    // Nor does the grant reach an ordinary chat, which still asks.
    let (_, chat) = call(
        &f.app,
        "POST",
        "/api/conversations",
        json!({"title":"Plain","model":"fixture-model"}),
        &admin,
    )
    .await;
    let plain = chat["conversation"]["id"].as_str().unwrap().to_owned();
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{plain}/messages"),
            json!({"content":"Add a note","model":"fixture-model"}),
            &admin,
        ))
        .await
        .unwrap();
    let stream =
        tokio::spawn(async move { response.into_body().collect().await.unwrap().to_bytes() });
    let (call_id, offered) = pending(&f.pool).await;
    assert_eq!((call_id.as_str(), offered), ("call_note", None));
    // A card outside a routine cannot be allowed for one.
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/conversations/{plain}/approvals"),
        json!({"callId":"call_note","generationId":approval_generation(&f.pool, "call_note").await,"decision":"allow","routine":true}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    call(
        &f.app,
        "POST",
        &format!("/api/conversations/{plain}/approvals"),
        json!({"callId":"call_note","generationId":approval_generation(&f.pool, "call_note").await,"decision":"deny"}),
        &admin,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(20), stream)
        .await
        .unwrap()
        .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_stops_at_its_time_limit_as_stop_does(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine("Slow", "Think slowly about the queue", false),
    )
    .await;
    let run = run_now(&f, &admin, &id).await;
    // A second Run now while it goes is refused.
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/routines/{id}/run"),
        json!({}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    tokio::time::sleep(Duration::from_millis(500)).await;
    sqlx::query("UPDATE routine_runs SET deadline_at = NOW() WHERE id = $1")
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("stopped", "Stopped at the time limit (10 minutes)")
    );
    let reply: (String, Option<String>) = sqlx::query_as("SELECT status, error_message FROM messages WHERE conversation_id = $1 AND role = 'assistant'")
        .bind(chat.unwrap())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(
        reply,
        ("interrupted".into(), Some("Response stopped".into()))
    );
    let failures: i32 = sqlx::query_scalar("SELECT failures FROM routines WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(failures, 0, "a stop is not a failure");
}

/// Runs the routine once: quiet when `quiet`, otherwise it reports. Returns its chat.
async fn one_run(f: &Fixture, session: &(String, String), id: &str, quiet: bool) -> Uuid {
    *f.script.lock().unwrap() = if quiet {
        calls(&[(
            "call_quiet",
            "nothing_to_report",
            json!({"reason":"Nothing new"}),
        )])
    } else {
        json!([])
    };
    let run = run_now(f, session, id).await;
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        status,
        if quiet { "quiet" } else { "reported" },
        "{summary}"
    );
    chat.unwrap()
}

/// Whether a chat is still there, waiting a moment for one being deleted.
async fn kept(pool: &PgPool, chat: Uuid) -> bool {
    for _ in 0..50 {
        let there: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversations WHERE id = $1)")
                .bind(chat)
                .fetch_one(pool)
                .await
                .unwrap();
        if !there {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    true
}

#[sqlx::test(migrations = "./migrations")]
async fn a_quiet_runs_unopened_chat_goes_when_the_run_leaves_the_history(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine("New papers", "Look for new papers", true),
    )
    .await;
    let unopened = one_run(&f, &admin, &id, true).await;
    let opened = one_run(&f, &admin, &id, true).await;
    let (status, _) = call(
        &f.app,
        "GET",
        &format!("/api/conversations/{opened}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reported = one_run(&f, &admin, &id, false).await;
    // 199 later runs, so that the next run's ending drops those three off the history.
    sqlx::query(
        "INSERT INTO routine_runs (id, routine_id, owner_id, status, started_at, deadline_at, ended_at)
         SELECT gen_random_uuid(), r.id, r.owner_id, 'reported',
                (SELECT MAX(started_at) FROM routine_runs WHERE routine_id = r.id) + make_interval(secs => k / 1000000.0),
                NOW() + INTERVAL '10 minutes', NOW()
         FROM routines r CROSS JOIN generate_series(1, 199) k WHERE r.id = $1",
    )
    .bind(Uuid::parse_str(&id).unwrap())
    .execute(&f.pool)
    .await
    .unwrap();
    let newest = one_run(&f, &admin, &id, true).await;
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs WHERE routine_id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(left, 200);
    assert!(
        !kept(&f.pool, unopened).await,
        "an unopened quiet run's chat goes with it"
    );
    assert!(
        kept(&f.pool, opened).await,
        "a chat the person opened stays"
    );
    assert!(
        kept(&f.pool, reported).await,
        "a report's chat is an ordinary chat"
    );
    assert!(
        kept(&f.pool, newest).await,
        "a run still in the history keeps its chat"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn deleting_a_routine_deletes_its_quiet_runs_unopened_chats(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine("New papers", "Look for new papers", true),
    )
    .await;
    let unopened = one_run(&f, &admin, &id, true).await;
    let opened = one_run(&f, &admin, &id, true).await;
    call(
        &f.app,
        "GET",
        &format!("/api/conversations/{opened}"),
        Value::Null,
        &admin,
    )
    .await;
    let reported = one_run(&f, &admin, &id, false).await;
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!kept(&f.pool, unopened).await);
    assert!(kept(&f.pool, opened).await);
    assert!(kept(&f.pool, reported).await);
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_the_persons_own_daily_allowance_refuses_is_skipped_and_says_so(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(&f, &admin, routine("Queue check", "Check my queue", false)).await;
    sqlx::query(
        "INSERT INTO user_limit_overrides (user_id, limits)
         SELECT id, $1 FROM users WHERE username = 'test-admin'",
    )
    .bind(json!({"dailyRequests": 1}))
    .execute(&f.pool)
    .await
    .unwrap();
    one_run(&f, &admin, &id, false).await;
    let run = run_now(&f, &admin, &id).await;
    let (status, summary, chat) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str(), chat),
        (
            "skipped",
            "Your daily Chat request limit has been reached; it runs at the next time",
            None
        )
    );
    let failures: i32 = sqlx::query_scalar("SELECT failures FROM routines WHERE id = $1")
        .bind(Uuid::parse_str(&id).unwrap())
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert_eq!(failures, 0, "a skip is not a failure");
}

#[sqlx::test(migrations = "./migrations")]
async fn renew_never_brings_the_end_date_closer(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let today: chrono::NaiveDate =
        sqlx::query_scalar("SELECT (NOW() AT TIME ZONE 'Europe/Berlin')::date")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    let mut far = routine("Far", "Check my queue", false);
    far["endsOn"] = json!(today + chrono::Duration::days(60));
    let far = make(&f, &admin, far).await;
    let mut near = routine("Near", "Check my queue", false);
    near["endsOn"] = json!(today + chrono::Duration::days(2));
    let near = make(&f, &admin, near).await;
    for (id, ends) in [(far, 60), (near, 30)] {
        let (status, body) = call(
            &f.app,
            "POST",
            &format!("/api/routines/{id}/renew"),
            json!({}),
            &admin,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["routine"]["endsOn"],
            json!(today + chrono::Duration::days(ends)),
            "{body}"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_with_workspace_off_never_starts_one_for_its_workers(pool: PgPool) {
    let f = fixture_with(pool, true).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    sqlx::query("INSERT INTO model_profiles (model_id, name, worker) VALUES ('fixture-worker', 'Worker', TRUE)")
        .execute(&f.pool)
        .await
        .unwrap();
    let id = make(&f, &admin, routine("Survey", "Survey the queue", false)).await;
    let run = run_now(&f, &admin, &id).await;
    assert_eq!(ended(&f.pool, run).await.0, "reported");
    let request = f.gateway_seen.lock().unwrap()[0].clone();
    let delegate = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "delegate")
        .expect("workers are offered")
        .clone();
    let about = delegate["function"]["description"].as_str().unwrap();
    assert!(about.contains("no tools or files"), "{about}");
    assert!(delegate["function"]["parameters"]["properties"]
        .get("repo")
        .is_none());
}

#[sqlx::test(migrations = "./migrations")]
async fn in_a_run_a_change_that_may_destroy_waits_whatever_the_chat_allows(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let (status, created) = call(
        &f.app,
        "POST",
        "/api/connections",
        json!({"name":"Fixture","url":f.mcp_url,"token":TOKEN}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let connection: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    let id = make(
        &f,
        &admin,
        routine("Nightly", "Resubmit what failed", false),
    )
    .await;
    *f.script.lock().unwrap() = calls(&[
        ("call_a", "fixture__submit_job", json!({"script":"a.sh"})),
        ("call_b", "fixture__submit_job", json!({"script":"b.sh"})),
    ]);
    let run = run_now(&f, &admin, &id).await;
    let (call_id, _) = pending(&f.pool).await;
    assert_eq!(call_id, "call_a");
    let chat: Uuid = sqlx::query_scalar("SELECT conversation_id FROM routine_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    // The person turns Auto on in the run's chat and allows the tool for the chat.
    sqlx::query("UPDATE conversations SET auto_approve = TRUE WHERE id = $1")
        .bind(chat)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) = call(
        &f.app,
        "POST",
        &format!("/api/conversations/{chat}/approvals"),
        json!({"callId":"call_a","generationId":approval_generation(&f.pool, "call_a").await,"decision":"allow","remember":true}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // The next change that may destroy still waits for a person.
    let (call_id, _) = pending(&f.pool).await;
    assert_eq!(call_id, "call_b");
    assert_eq!(tool_calls(&f.mcp_seen), ["submit_job"]);
    call(
        &f.app,
        "POST",
        &format!("/api/conversations/{chat}/approvals"),
        json!({"callId":"call_b","generationId":approval_generation(&f.pool, "call_b").await,"decision":"deny"}),
        &admin,
    )
    .await;
    ended(&f.pool, run).await;
    assert_eq!(tool_calls(&f.mcp_seen), ["submit_job"]);
    // A connection whose owner turned confirmation off runs without asking, in a
    // routine's run as anywhere.
    sqlx::query("UPDATE connections SET confirm_actions = FALSE WHERE id = $1")
        .bind(connection)
        .execute(&f.pool)
        .await
        .unwrap();
    let run = run_now(&f, &admin, &id).await;
    assert_eq!(ended(&f.pool, run).await.0, "reported");
    assert_eq!(
        tool_calls(&f.mcp_seen),
        ["submit_job", "submit_job", "submit_job"]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stop_at_the_time_limit_that_fails_is_tried_again(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    // The first Stop fails, as a passing database error would.
    sqlx::query("CREATE SEQUENCE stop_tries")
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE FUNCTION fail_first_stop() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF NEW.generation_cancel_requested AND NOT OLD.generation_cancel_requested THEN
             IF nextval('stop_tries') = 1 THEN
               RAISE EXCEPTION 'the database went away for a moment';
             END IF;
           END IF;
           RETURN NEW;
         END $$",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_first_stop BEFORE UPDATE ON conversations
         FOR EACH ROW EXECUTE FUNCTION fail_first_stop()",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let id = make(
        &f,
        &admin,
        routine("Slow", "Think slowly about the queue", false),
    )
    .await;
    let run = run_now(&f, &admin, &id).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    sqlx::query("UPDATE routine_runs SET deadline_at = NOW() WHERE id = $1")
        .bind(run)
        .execute(&f.pool)
        .await
        .unwrap();
    // The model would answer after a minute; the Stop tried again ends it well before.
    let (status, summary, _) = ended(&f.pool, run).await;
    assert_eq!(
        (status.as_str(), summary.as_str()),
        ("stopped", "Stopped at the time limit (10 minutes)")
    );
    let tries: i64 = sqlx::query_scalar("SELECT last_value FROM stop_tries")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(tries >= 2, "the Stop was tried again");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_quiet_runs_chat_the_person_took_up_is_kept_when_the_routine_goes(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(
        &f,
        &admin,
        routine("New papers", "Look for new papers", true),
    )
    .await;
    let untouched = one_run(&f, &admin, &id, true).await;
    let restored = one_run(&f, &admin, &id, true).await;
    let rearchived = one_run(&f, &admin, &id, true).await;
    let continued = one_run(&f, &admin, &id, true).await;
    // Restored from the archive in bulk, without opening it.
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/conversations/bulk",
        json!({"ids":[restored, rearchived],"action":"unarchive"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Then archived again: it was taken up all the same.
    let (status, _) = call(
        &f.app,
        "POST",
        "/api/conversations/bulk",
        json!({"ids":[rearchived],"action":"archive"}),
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    // Written in without being opened, as an MCP client does.
    *f.script.lock().unwrap() = json!([]);
    let response = f
        .app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{continued}/messages"),
            json!({"content":"Which of them is newest?","model":"fixture-model"}),
            &admin,
        ))
        .await
        .unwrap();
    response.into_body().collect().await.unwrap();
    for _ in 0..100 {
        let going: bool = sqlx::query_scalar(
            "SELECT active_generation IS NOT NULL FROM conversations WHERE id = $1",
        )
        .bind(continued)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if !going {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Archived again, so only what was written in it says it was taken up.
    sqlx::query("UPDATE conversations SET archived = TRUE WHERE id = $1")
        .bind(continued)
        .execute(&f.pool)
        .await
        .unwrap();
    let (status, _) = call(
        &f.app,
        "DELETE",
        &format!("/api/routines/{id}"),
        Value::Null,
        &admin,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!kept(&f.pool, untouched).await, "nobody took it up");
    assert!(kept(&f.pool, restored).await, "restored from the archive");
    assert!(
        kept(&f.pool, rearchived).await,
        "restored, then archived again"
    );
    assert!(kept(&f.pool, continued).await, "written in");
}

/// The reply a step waiting for approval belongs to, as its card names it.
async fn approval_generation(pool: &PgPool, call: &str) -> String {
    sqlx::query_scalar("SELECT COALESCE((SELECT generation_id::text FROM tool_approvals WHERE call_id=$1 ORDER BY created_at DESC LIMIT 1), '00000000-0000-0000-0000-000000000000')")
        .bind(call)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn opening_a_runs_chat_marks_it_seen_and_an_unchanged_poll_writes_nothing(pool: PgPool) {
    let f = fixture(pool).await;
    let admin = login(&f.app).await;
    turn_on(&f, &admin).await;
    let id = make(&f, &admin, routine("Digest", "Summarise the week", false)).await;
    let chat = one_run(&f, &admin, &id, false).await;
    let seen = || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT seen_at IS NOT NULL FROM routine_runs WHERE conversation_id = $1",
        )
        .bind(chat)
        .fetch_one(&f.pool)
        .await
        .unwrap()
    };
    assert!(!seen().await);
    let path = format!("/api/conversations/{chat}");
    let response = f
        .app
        .clone()
        .oneshot(req("GET", &path, Value::Null, &admin))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let tag = response.headers()["etag"].clone();
    assert!(seen().await, "opening the chat marks the run seen");
    // A poll that finds the chat as the browser has it is answered without a write.
    sqlx::query("UPDATE routine_runs SET seen_at = NULL WHERE conversation_id = $1")
        .bind(chat)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut poll = req("GET", &path, Value::Null, &admin);
    poll.headers_mut().insert("if-none-match", tag);
    let response = f.app.clone().oneshot(poll).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert!(!seen().await);
}
