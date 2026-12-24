//! End-to-end router + real HTTP gateway tests. Requires a disposable DATABASE_URL.
mod common;
use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Request, StatusCode},
    response::{sse::Event, IntoResponse, Sse},
    routing::{get, post},
    Json, Router,
};
use common::Chats;
use futures_util::StreamExt;
use http_body_util::BodyExt;
use obleth_chat::{
    auth::{Auth, AuthConfig},
    gateway::Gateway,
    router, AppState,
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
#[derive(Clone)]
struct Fake {
    jwks: Value,
    seen: Arc<Mutex<Vec<Value>>>,
    /// Model catalog requests.
    listed: Arc<Mutex<usize>>,
}
fn verify(headers: &HeaderMap, f: &Fake) -> Value {
    let raw = headers
        .get("authorization")
        .unwrap()
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let jwk: &Value = &f.jwks["keys"][0];
    let key = jsonwebtoken::DecodingKey::from_rsa_components(
        jwk["n"].as_str().unwrap(),
        jwk["e"].as_str().unwrap(),
    )
    .unwrap();
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::RS256);
    validation.set_issuer(&[ORIGIN]);
    validation.set_audience(&["obleth"]);
    let decoded = jsonwebtoken::decode::<Value>(raw, &key, &validation).unwrap();
    assert_eq!(decoded.header.kid.as_deref(), jwk["kid"].as_str());
    assert!(
        decoded.claims["exp"].as_u64().unwrap() - decoded.claims["iat"].as_u64().unwrap() <= 300
    );
    decoded.claims
}
async fn fake_models(State(f): State<Fake>, headers: HeaderMap) -> Json<Value> {
    let _ = verify(&headers, &f);
    *f.listed.lock().unwrap() += 1;
    Json(json!({"data":[{"id":"fixture-model"},{"id":"routed-model"}]}))
}
async fn fake_chat(
    State(f): State<Fake>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let claims = verify(&headers, &f);
    assert!(headers.get("x-obleth-session-id").is_some());
    assert_eq!(body["stream_options"]["include_usage"], true);
    let messages = body["messages"].as_array().unwrap();
    let mode = messages.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_string();
    // No output limit is sent unless someone set one: the model's own applies. Follow-up
    // questions, written after a reply from the question and answer, have a small one.
    let follow_up =
        serde_json::from_str::<Value>(&mode).is_ok_and(|v| v.get("userQuestion").is_some());
    assert!(follow_up || body.get("max_tokens").is_none(), "{body}");
    // Chat's note after a dropped connection: the "model" carries on, or drops again.
    let dropped = mode.starts_with("[Chat: the connection to the model dropped");
    let always = messages.iter().any(|m| m["content"] == "always-broken");
    f.seen
        .lock()
        .unwrap()
        .push(json!({"claims":claims,"body":body,"effort":headers.get("x-obleth-effort").and_then(|v| v.to_str().ok())}));
    // A gateway that fails a request outright: once, every time, or refusing it.
    let attempts = f
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| {
            seen["body"]["messages"].as_array().unwrap().last().unwrap()["content"] == mode
        })
        .count();
    let failure = match mode.as_str() {
        "flaky" if attempts == 1 => Some((StatusCode::SERVICE_UNAVAILABLE, "upstream hiccup")),
        // A proxy in front of the model that timed out waiting for it.
        "timed-out-then-silent" if attempts == 1 => {
            Some((StatusCode::from_u16(524).unwrap(), "a timeout occurred"))
        }
        "down" => Some((StatusCode::SERVICE_UNAVAILABLE, "upstream hiccup")),
        "refused" => Some((StatusCode::BAD_REQUEST, "bad input")),
        _ => None,
    };
    if let Some((status, reason)) = failure {
        return (status, Json(json!({"error":{"message":reason}}))).into_response();
    }
    // Auto is the gateway's router: the stream names the model it chose.
    let served = (body["model"] == "auto").then_some("routed-model");
    let stream = async_stream::stream! {
        // An upstream that keeps the connection open while it waits, and never writes:
        // comments, empty chunks, and usage that never moves.
        if mode == "timed-out-then-silent" {
            loop {
                yield Ok::<_,Infallible>(Event::default().comment("keep-alive"));
                yield Ok(Event::default().data(json!({"choices":[{"delta":{}}]}).to_string()));
                yield Ok(Event::default().data(json!({"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":0,"total_tokens":12}}).to_string()));
                yield Ok(Event::default().data(json!({"choices":[],"usage":{}}).to_string()));
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        if dropped {
            if !always {
                yield Ok::<_,Infallible>(Event::default().data(json!({"choices":[{"delta":{"content":" and the rest."},"finish_reason":"stop"}],"usage":{"prompt_tokens":20,"completion_tokens":4,"total_tokens":24}}).to_string()));
                yield Ok(Event::default().data("[DONE]"));
            }
            return;
        }
        if mode == "oversized-reasoning" {
            for _ in 0..2 {
                yield Ok::<_,Infallible>(Event::default().data(json!({"choices":[{"delta":{"reasoning":"r".repeat(512 * 1024)}}]}).to_string()));
            }
        } else {
            // Providers may mirror aliases; a client must display each token once.
            yield Ok::<_,Infallible>(Event::default().data(json!({"choices":[{"delta":{"reasoning_content":"Plan α", "reasoning":"Plan α", "content":null}}]}).to_string()));
            yield Ok(Event::default().data(json!({"choices":[{"delta":{"reasoning":" then answer.", "reasoning_details":[{"type":"reasoning.encrypted","data":"never-display"}]}}]}).to_string()));
        }
        if mode == "thinking-only" {tokio::time::sleep(Duration::from_secs(30)).await;}
        yield Ok::<_,Infallible>(Event::default().data(json!({"model":served,"choices":[{"delta":{"content":if mode=="slow"{"Partial answer"}else{"Hello α"}}}]}).to_string()));
        if mode=="slow" {tokio::time::sleep(Duration::from_secs(30)).await;}
        if mode=="background" {tokio::time::sleep(Duration::from_secs(2)).await;}
        if mode!="broken" && mode!="always-broken" {yield Ok(Event::default().data(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}).to_string()));yield Ok(Event::default().data("[DONE]"));}
    };
    // The router says why it chose, as the gateway does for an auto request.
    let why = if served.is_some() {
        "topics=coding; difficulty=2; from=heuristic; needs=tools; candidates=3"
    } else {
        ""
    };
    (
        [
            ("x-obleth-request-id", "fixture-request"),
            (
                "x-obleth-auto-reason",
                if served.is_some() { "fresh" } else { "" },
            ),
            ("x-obleth-auto-why", why),
            // The models it ranked next: one in the catalog, one nobody may use.
            (
                "x-obleth-auto-next",
                if served.is_some() {
                    "fixture-model;gap=0.010, unlisted-model;gap=0.200"
                } else {
                    ""
                },
            ),
        ],
        Sse::new(stream),
    )
        .into_response()
}
async fn fixture(pool: PgPool) -> (Router, AppState, Fake, tokio::task::JoinHandle<()>) {
    fixture_with(pool, |_| {}).await
}
/// The fixture, with the app's state changed by `adjust` before it serves.
async fn fixture_with(
    pool: PgPool,
    adjust: impl FnOnce(&mut AppState),
) -> (Router, AppState, Fake, tokio::task::JoinHandle<()>) {
    let pem = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)
        .unwrap()
        .to_pkcs8_pem(Default::default())
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let gateway = Gateway::new(base, pem.as_bytes(), ORIGIN.into(), "obleth".into()).unwrap();
    let fake = Fake {
        jwks: gateway.jwks(),
        seen: Arc::new(Mutex::new(vec![])),
        listed: Arc::default(),
    };
    let r = Router::new()
        .route("/v1/models", get(fake_models))
        .route("/v1/chat/completions", post(fake_chat))
        .with_state(fake.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, r).await.unwrap();
    });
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
    let mut state = AppState::new(auth, pool, Some(gateway), 4);
    state.followups_enabled = false;
    adjust(&mut state);
    (router(state.clone(), "branding".into()), state, fake, task)
}
fn req(method: &str, path: &str, body: Value, cookie: &str, csrf: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN)
        .header("cookie", cookie)
        .header("x-csrf-token", csrf)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}
async fn value(r: axum::response::Response) -> Value {
    serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap()
}
async fn login(app: &Router, name: &str) -> (String, String, Value) {
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/auth/login",
            json!({"username":name,"password":PASSWORD}),
            "",
            "",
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
        .to_string();
    let session = value(response).await;
    (
        cookie,
        session["csrfToken"].as_str().unwrap().to_string(),
        session,
    )
}
async fn conversation(app: &Router, cookie: &str, csrf: &str) -> String {
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/conversations",
            json!({"title":"Test conversation","model":"fixture-model"}),
            cookie,
            csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    value(response).await["conversation"]["id"]
        .as_str()
        .unwrap()
        .into()
}
async fn fetch(app: &Router, path: &str, headers: &[(&str, &str)]) -> axum::response::Response {
    let mut request = Request::builder().uri(path);
    for (key, value) in headers {
        request = request.header(*key, *value);
    }
    app.clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn without_an_interface_server_branding_still_loads_and_pages_say_so(pool: PgPool) {
    let (app, _, _, task) = fixture(pool).await;
    let config = fetch(&app, "/site.config.js", &[]).await;
    assert_eq!(config.status(), StatusCode::OK);
    // Branding is kept a few minutes and revalidated by date, and compressed.
    assert_eq!(config.headers()["cache-control"], "public, max-age=300");
    let modified = config.headers()["last-modified"]
        .to_str()
        .unwrap()
        .to_owned();
    let again = fetch(&app, "/site.config.js", &[("if-modified-since", &modified)]).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(again.headers()["cache-control"], "public, max-age=300");
    let packed = fetch(&app, "/site.config.js", &[("accept-encoding", "gzip")]).await;
    assert_eq!(packed.headers()["content-encoding"], "gzip");
    let logo = fetch(&app, "/assets/obleth-ink.svg", &[]).await;
    assert_eq!(logo.status(), StatusCode::OK);
    assert_eq!(logo.headers()["cache-control"], "public, max-age=300");
    assert_eq!(
        fetch(&app, "/assets/missing.svg", &[]).await.headers()["cache-control"],
        "no-store"
    );
    let page = fetch(&app, "/", &[]).await;
    assert_eq!(page.status(), StatusCode::SERVICE_UNAVAILABLE);
    let headers = page.headers().clone();
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(headers["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("script-src 'self'"));
    for path in ["/api/session", "/api/missing", "/healthz"] {
        let response = fetch(&app, path, &[("accept-encoding", "gzip, br")]).await;
        assert_eq!(response.headers()["cache-control"], "no-store", "{path}");
        assert!(
            response.headers().get("content-encoding").is_none(),
            "{path}"
        );
    }
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn real_gateway_identity_stream_persistence_and_user_isolation(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool.clone()).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    assert_eq!(
        app.clone()
            .oneshot(req("GET", "/api/models", json!(null), &cookie, ""))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let id = conversation(&app, &cookie, &csrf).await;
    let mut send = req(
        "POST",
        &format!("/api/conversations/{id}/messages"),
        json!({"content":"hello","model":"fixture-model"}),
        &cookie,
        &csrf,
    );
    send.headers_mut()
        .insert("accept-encoding", "gzip, br".parse().unwrap());
    let response = app.clone().oneshot(send).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.headers().get("content-encoding").is_none());
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("event: delta"));
    assert!(text.contains("event: reasoning"));
    assert_eq!(text.matches("Plan α").count(), 1);
    assert!(!text.contains("never-display"));
    assert!(text.contains("Hello α"));
    assert!(text.contains("\"status\":\"completed\""));
    let uid = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let saved = state
        .store
        .get(uid, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    assert_eq!(saved.messages[1].status, "completed");
    assert_eq!(saved.messages[1].content, "Hello α");
    assert_eq!(saved.messages[1].reasoning_content, "Plan α then answer.");
    assert_eq!(saved.reasoning_effort, "medium");
    assert_eq!(
        saved.messages[1].usage.as_ref().unwrap()["total_tokens"],
        15
    );
    assert_eq!(
        saved.messages[1].request_id.as_deref(),
        Some("fixture-request")
    );
    assert_eq!(
        fake.seen.lock().unwrap()[0]["claims"]["sub"],
        uid.to_string()
    );
    assert_eq!(
        fake.seen.lock().unwrap()[0]["body"]["reasoning_effort"],
        "medium"
    );
    let user=app.clone().oneshot(req("POST","/api/admin/users",json!({"username":"second-user","password":PASSWORD,"displayName":"Second user","role":"user"}),&cookie,&csrf)).await.unwrap();
    assert_eq!(user.status(), StatusCode::CREATED);
    let (other, other_csrf, _) = login(&app, "second-user").await;
    assert_eq!(
        app.clone()
            .oneshot(req(
                "GET",
                &format!("/api/conversations/{id}"),
                json!(null),
                &other,
                ""
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.clone()
            .oneshot(req(
                "DELETE",
                &format!("/api/conversations/{id}"),
                json!(null),
                &other,
                &other_csrf
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    // Another owner's chat is rejected before any gateway request.
    let seen = fake.seen.lock().unwrap().len();
    assert_eq!(
        app.clone()
            .oneshot(req(
                "POST",
                &format!("/api/conversations/{id}/messages"),
                json!({"content":"intrude","model":"fixture-model"}),
                &other,
                &other_csrf
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(fake.seen.lock().unwrap().len(), seen);
    let other_list = value(
        app.clone()
            .oneshot(req("GET", "/api/conversations", json!(null), &other, ""))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(other_list["conversations"], json!([]));
    let restarted = router(state.clone(), "branding".into());
    let persisted = value(
        restarted
            .oneshot(req(
                "GET",
                &format!("/api/conversations/{id}"),
                json!(null),
                &cookie,
                "",
            ))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        persisted["conversation"]["messages"][1]["content"],
        "Hello α"
    );
    assert_eq!(
        persisted["conversation"]["messages"][1]["reasoningContent"],
        "Plan α then answer."
    );
    assert_eq!(persisted["conversation"]["reasoningEffort"], "medium");
    assert_eq!(
        persisted["conversation"]["messages"][1]["finishReason"],
        "stop"
    );
    assert_eq!(
        persisted["conversation"]["messages"][1]["settings"]["model"],
        "fixture-model"
    );
    let metrics = state.metrics.render();
    assert!(!metrics.contains(&id));
    assert!(!metrics.contains("test-admin"));
    assert!(metrics.contains("obleth_chat_generations_total{outcome=\"completed\"} 1"));
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn disconnect_keeps_running_explicit_stop_saves_partial_and_broken_stream_is_carried_on(
    pool: PgPool,
) {
    let (app, state, fake, task) = fixture(pool).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let id = conversation(&app, &cookie, &csrf).await;
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"slow","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let mut seen = String::new();
    while !seen.contains("Partial answer") {
        seen.push_str(&String::from_utf8_lossy(
            &stream.next().await.unwrap().unwrap(),
        ));
    }
    drop(stream);
    // Leaving the browser detaches only. Checkpointed output is readable from
    // another replica while the upstream response is still running.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let progress = state
        .store
        .get(owner, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    assert_eq!(progress.messages[1].status, "pending");
    assert_eq!(progress.messages[1].content, "Partial answer");
    let replica = router(state.clone(), "branding".into());
    let stopped = replica
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/stop"),
            json!({"generationId":progress.active_generation_id.unwrap()}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(stopped.status(), StatusCode::OK);
    let asked = std::time::Instant::now();
    let saved = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let c = state
                .store
                .get(owner, Uuid::parse_str(&id).unwrap())
                .await
                .unwrap();
            if c.messages[1].status != "pending" {
                break c;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // Stop wakes the reply at once rather than at its next check.
    assert!(
        asked.elapsed() < Duration::from_millis(700),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(saved.messages[1].status, "interrupted");
    assert_eq!(saved.messages[1].content, "Partial answer");
    assert_eq!(saved.messages[1].reasoning_content, "Plan α then answer.");
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"broken","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let _ = response.into_body().collect().await.unwrap();
    let saved = state
        .store
        .get(owner, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    // A stream that drops once is carried on: the model is handed what it wrote.
    assert_eq!(saved.messages[3].status, "completed");
    assert_eq!(saved.messages[3].content, "Hello α and the rest.");
    assert_eq!(saved.messages[3].reasoning_content, "Plan α then answer.");
    let retry = fake.seen.lock().unwrap().last().unwrap()["body"]["messages"].clone();
    let retry = retry.as_array().unwrap();
    assert_eq!(retry[retry.len() - 2]["role"], "assistant");
    assert_eq!(retry[retry.len() - 2]["content"], "Hello α");
    // The dropped request reported no usage, so the turn's is a part: not complete,
    // and the allowance is charged an estimate for the request on top.
    let (total, complete, charged, context): (Option<i64>, bool, Option<i64>, i64) =
        sqlx::query_as(
            "SELECT g.total_tokens, g.usage_complete, g.charged_tokens, g.context_bytes FROM generation_usage g
             JOIN messages m ON m.generation_id = g.generation_id WHERE m.id = $1",
        )
        .bind(saved.messages[3].id)
        .fetch_one(&state.store.pool)
        .await
        .unwrap();
    assert_eq!((total, complete), (Some(24), false));
    assert_eq!(charged, Some(24 + (context + 3) / 4));
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"always-broken","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let _ = response.into_body().collect().await.unwrap();
    let saved = state
        .store
        .get(owner, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    // One that keeps dropping ends the reply, keeping what arrived.
    assert_eq!(saved.messages[5].status, "error");
    assert_eq!(
        saved.messages[5].error_message.as_deref(),
        Some("The connection to the model kept dropping")
    );
    assert_eq!(saved.messages[5].content, "Hello α");
    // None of its requests reported any usage: each is charged by an estimate, and
    // the count of them stays out of the stored reply.
    let asked = fake
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["body"].to_string().contains("always-broken"))
        .count() as i64;
    assert!(asked > 1);
    let (total, complete, charged, context, output, usage): (
        Option<i64>,
        bool,
        Option<i64>,
        i64,
        i64,
        Option<Value>,
    ) = sqlx::query_as(
        "SELECT g.total_tokens, g.usage_complete, g.charged_tokens, g.context_bytes,
             (OCTET_LENGTH(m.content)+OCTET_LENGTH(m.reasoning_content))::bigint, m.usage
         FROM generation_usage g JOIN messages m ON m.generation_id = g.generation_id WHERE m.id = $1",
    )
    .bind(saved.messages[5].id)
    .fetch_one(&state.store.pool)
    .await
    .unwrap();
    assert_eq!((total, complete, usage), (None, false, None));
    assert_eq!(
        charged,
        Some(asked * ((context + 3) / 4) + (output + 3) / 4)
    );
    assert_eq!(state.metrics.streams.get(), 0);
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_gateway_failure_at_step_start_is_sent_again_like_a_drop(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let id = conversation(&app, &cookie, &csrf).await;
    // (message, stored status, stored error, requests the gateway saw)
    let cases = [
        // Failing once is carried on.
        ("flaky", "completed", None, 2),
        // Failing every time ends the reply after MAX_DROPS more tries.
        (
            "down",
            "error",
            Some("The gateway could not complete this request: upstream hiccup"),
            3,
        ),
        // A refusal is not sent again.
        (
            "refused",
            "error",
            Some("The gateway could not complete this request: bad input"),
            1,
        ),
    ];
    for (turn, (mode, status, error, requests)) in cases.into_iter().enumerate() {
        let response = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("/api/conversations/{id}/messages"),
                json!({"content":mode,"model":"fixture-model"}),
                &cookie,
                &csrf,
            ))
            .await
            .unwrap();
        let _ = response.into_body().collect().await.unwrap();
        let saved = state
            .store
            .get(owner, Uuid::parse_str(&id).unwrap())
            .await
            .unwrap();
        let reply = &saved.messages[2 * turn + 1];
        assert_eq!(reply.status, status, "{mode}");
        assert_eq!(reply.error_message.as_deref(), error, "{mode}");
        if status == "completed" {
            assert_eq!(reply.content, "Hello α");
        }
        let seen = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| {
                seen["body"]["messages"].as_array().unwrap().last().unwrap()["content"] == mode
            })
            .count();
        assert_eq!(seen, requests, "{mode}");
    }
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_model_that_keeps_the_connection_open_but_writes_nothing_stalls(pool: PgPool) {
    let (app, state, fake, task) = fixture_with(pool, |s| s.stall = Duration::from_secs(2)).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let id = conversation(&app, &cookie, &csrf).await;
    let send = app.clone().oneshot(req(
        "POST",
        &format!("/api/conversations/{id}/messages"),
        json!({"content":"timed-out-then-silent","model":"fixture-model"}),
        &cookie,
        &csrf,
    ));
    // The gateway's timeout is sent again; the stream that follows keeps the connection
    // open with comments, empty chunks and unchanged usage only, which must not count as
    // the model writing.
    let response = tokio::time::timeout(Duration::from_secs(30), send)
        .await
        .expect("the turn stops waiting")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), response.into_body().collect())
        .await
        .expect("the turn stops waiting")
        .unwrap();
    let saved = state
        .store
        .get(owner, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    let reply = &saved.messages[1];
    assert_eq!(reply.status, "error");
    assert!(
        reply
            .error_message
            .as_deref()
            .is_some_and(|e| e.starts_with("The model sent nothing for")),
        "{:?}",
        reply.error_message
    );
    assert_eq!(
        fake.seen.lock().unwrap().len(),
        2,
        "the 524 was sent again once"
    );
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn auto_goes_to_the_gateway_router_and_records_the_model_it_chose(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/conversations",
            json!({"title":"Routed", "model":"auto"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let id = value(response).await["conversation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for (effort, header) in [("high", json!("high")), ("medium", Value::Null)] {
        let response = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("/api/conversations/{id}/messages"),
                json!({"content":"Question", "model":"auto", "reasoningEffort":effort}),
                &cookie,
                &csrf,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = String::from_utf8(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        assert!(
            body.contains("event: model")
                && body.contains("routed-model")
                && body.contains(r#""why":{"candidates":3"#),
            "{body}"
        );
        let seen = fake.seen.lock().unwrap().last().unwrap().clone();
        assert_eq!(seen["body"]["model"], "auto");
        assert_eq!(seen["effort"], header);
    }
    let chat = state
        .store
        .get(owner, Uuid::parse_str(&id).unwrap())
        .await
        .unwrap();
    let reply = chat
        .messages
        .iter()
        .rfind(|m| m.role == "assistant")
        .unwrap();
    let settings = reply.settings.clone().unwrap();
    assert_eq!(settings["model"], "routed-model");
    assert_eq!(settings["auto"], true);
    // Why it chose that model is kept with the reply, as the gateway said it.
    assert_eq!(
        settings["autoWhy"],
        json!({"reason":"fresh","topics":["coding"],"difficulty":2,"from":"heuristic","needs":["tools"],"candidates":3,
            "next":[{"model":"fixture-model","gap":0.01},{"model":"unlisted-model","gap":0.2}]})
    );
    // Nobody turned comparing on: the reply stands alone.
    assert!(settings.get("compare").is_none());
    assert_eq!(fake.seen.lock().unwrap().len(), 2);
    task.abort();
}

/// Follow-up questions for an Auto reply are written by the model that answered,
/// under the name the reply is stored with.
#[sqlx::test(migrations = "./migrations")]
async fn an_auto_reply_gets_follow_ups_from_the_model_that_answered(pool: PgPool) {
    let (app, _, fake, task) = fixture_with(pool.clone(), |s| s.followups_enabled = true).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"Question", "model":"auto"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body().collect().await.unwrap();
    let asked = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let models: Vec<Value> = fake
                .seen
                .lock()
                .unwrap()
                .iter()
                .map(|seen| seen["body"]["model"].clone())
                .collect();
            if models.len() > 1 {
                return models;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the follow-up request was sent");
    assert_eq!(asked, [json!("auto"), json!("routed-model")]);
    task.abort();
}

/// The body of a reply's stream, read to its end.
async fn stream_text(response: axum::response::Response) -> String {
    assert_eq!(response.status(), StatusCode::OK);
    String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_reply_auto_chose_is_also_put_to_the_models_it_ranked_next(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool.clone()).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    // As installed nothing is compared; an administrator says when.
    let read = fetch(&app, "/api/admin/compare", &[("cookie", &cookie)]).await;
    assert_eq!(read.status(), StatusCode::OK);
    let installed = value(read).await;
    assert_eq!(installed["closeCall"], false);
    assert_eq!(installed["hard"], false);
    assert_eq!(installed["sampleEvery"], 0);
    let refused = app
        .clone()
        .oneshot(req(
            "PATCH",
            "/api/admin/compare",
            json!({"closeCall":true,"closeGap":2,"hard":false,"sampleEvery":0,"dailyLimit":1}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let saved = app
        .clone()
        .oneshot(req(
            "PATCH",
            "/api/admin/compare",
            json!({"closeCall":true,"closeGap":0.05,"hard":false,"sampleEvery":0,"dailyLimit":1}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(value(saved).await["closeCall"], true);
    let logged: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_events WHERE action = 'compare.update'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(logged, 1);

    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/conversations",
            json!({"title":"Routed", "model":"auto"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let id = value(response).await["conversation"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let chat_id = Uuid::parse_str(&id).unwrap();
    let ask = |content: &'static str, model: &'static str| {
        app.clone().oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":content, "model":model}),
            &cookie,
            &csrf,
        ))
    };
    // The versions of the chat's last reply, once `count` of them are there.
    let versions = |count: usize| {
        let (app, state, cookie, id) = (app.clone(), state.clone(), cookie.clone(), id.clone());
        async move {
            for _ in 0..100 {
                let chat = state.store.get(owner, chat_id).await.unwrap();
                let reply = chat.messages.last().unwrap().id;
                let listed = value(
                    fetch(
                        &app,
                        &format!("/api/conversations/{id}/messages/{reply}/versions"),
                        &[("cookie", &cookie)],
                    )
                    .await,
                )
                .await["versions"]
                    .as_array()
                    .unwrap()
                    .clone();
                if listed.len() >= count {
                    return listed;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("the second opinion never arrived");
        }
    };

    // Auto's pick was close: the runner-up answers too, in the background.
    let body = stream_text(ask("Question", "auto").await.unwrap()).await;
    assert!(body.contains(r#""comparePending":true"#), "{body}");
    let listed = versions(2).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0]["model"], "routed-model");
    assert_eq!(listed[0]["auto"], true);
    assert_eq!(listed[0]["second"], false);
    assert_eq!(listed[0]["selected"], true);
    assert_eq!(listed[1]["model"], "fixture-model");
    assert_eq!(listed[1]["auto"], false);
    assert_eq!(listed[1]["second"], true);
    assert_eq!(listed[1]["selected"], false);
    assert_eq!(listed[1]["status"], "completed");
    assert_eq!(listed[1]["content"], "Hello α");
    assert_eq!(listed[1]["usage"]["total_tokens"], 15);
    assert!(listed[1]["usage"]["first_token_ms"].is_u64());
    // It was asked the same thing, by name. The model nobody may use was not asked.
    {
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0]["body"]["model"], "auto");
        assert_eq!(seen[1]["body"]["model"], "fixture-model");
        assert_eq!(seen[1]["body"]["messages"], seen[0]["body"]["messages"]);
        assert!(seen[1]["body"].get("tools").is_none());
    }
    // The chat still shows Auto's reply, which says who else answered and why.
    let chat = state.store.get(owner, chat_id).await.unwrap();
    assert_eq!(chat.messages.len(), 2);
    let reply = chat.messages.last().unwrap();
    assert_eq!(reply.id.to_string(), listed[0]["id"].as_str().unwrap());
    assert_eq!(reply.versions.len(), 2);
    let note = &reply.settings.as_ref().unwrap()["compare"];
    assert_eq!(note["models"], json!(["fixture-model", "unlisted-model"]));
    assert_eq!(note["why"], "close");
    // It is a request of its own in the usage ledger.
    let ledger: Vec<(String, String, Option<i64>)> = sqlx::query_as(
        "SELECT model, status, total_tokens FROM generation_usage WHERE user_id = $1 AND purpose = 'compare'",
    )
    .bind(owner)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        ledger,
        [("fixture-model".into(), "completed".into(), Some(15))]
    );

    // Keeping the other answer: the chat goes on from it, with its model, and the
    // next message is taken as any other.
    let second = listed[1]["id"].as_str().unwrap();
    let kept = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages/{second}/select"),
            json!({}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(kept.status(), StatusCode::OK);
    let kept = value(kept).await["conversation"].clone();
    assert_eq!(kept["model"], "fixture-model");
    assert_eq!(kept["messages"][1]["id"], second);
    assert!(kept["settings"].get("compareOf").is_none(), "{kept}");
    // Back to Auto's own reply, whose settings also say what Auto chose and why.
    let auto_reply = listed[0]["id"].as_str().unwrap();
    let back = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages/{auto_reply}/select"),
            json!({}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(back.status(), StatusCode::OK);
    let back = value(back).await["conversation"].clone();
    assert!(back["settings"].get("autoWhy").is_none(), "{back}");
    assert!(back["settings"].get("auto").is_none(), "{back}");

    // A second reply is compared too; then the day's number is used up.
    let body = stream_text(ask("Another", "auto").await.unwrap()).await;
    assert!(body.contains(r#""comparePending":true"#), "{body}");
    assert_eq!(versions(2).await.len(), 2);
    let body = stream_text(ask("A third", "auto").await.unwrap()).await;
    assert!(!body.contains("comparePending"), "{body}");
    let chat = state.store.get(owner, chat_id).await.unwrap();
    assert!(chat
        .messages
        .last()
        .unwrap()
        .settings
        .as_ref()
        .unwrap()
        .get("compare")
        .is_none());

    // A reply to a model the person named is never compared.
    sqlx::query("UPDATE compare_settings SET sample_every = 1, daily_limit = 100")
        .execute(&pool)
        .await
        .unwrap();
    let body = stream_text(ask("Named", "fixture-model").await.unwrap()).await;
    assert!(!body.contains("comparePending"), "{body}");
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn effort_is_validated_persisted_forwarded_and_reasoning_is_not_replayed(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/conversations",
            json!({"title":"Reasoning", "model":"fixture-model", "reasoningEffort":"low"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let created = value(response).await;
    assert_eq!(created["conversation"]["reasoningEffort"], "low");
    let id = created["conversation"]["id"].as_str().unwrap();
    let chat_id = Uuid::parse_str(id).unwrap();
    let path = format!("/api/conversations/{id}");
    // Invalid effort is rejected before writing user messages or calling upstream.
    for effort in [json!("max"), json!(7), json!({"level":"high"})] {
        let response = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("{path}/messages"),
                json!({"content":"Question", "model":"fixture-model", "reasoningEffort":effort}),
                &cookie,
                &csrf,
            ))
            .await
            .unwrap();
        assert!(matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ));
    }
    assert!(state
        .store
        .get(owner, chat_id)
        .await
        .unwrap()
        .messages
        .is_empty());
    assert!(fake.seen.lock().unwrap().is_empty());
    for effort in ["none", "low", "medium", "high"] {
        let response = app
            .clone()
            .oneshot(req(
                "POST",
                &format!("{path}/messages"),
                json!({"content":"Question", "model":"fixture-model", "reasoningEffort":effort}),
                &cookie,
                &csrf,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.into_body().collect().await.unwrap();
        assert_eq!(
            fake.seen.lock().unwrap().last().unwrap()["body"]["reasoning_effort"],
            effort
        );
        assert_eq!(
            state
                .store
                .get(owner, chat_id)
                .await
                .unwrap()
                .reasoning_effort,
            effort
        );
    }
    let response = app
        .clone()
        .oneshot(req(
            "PATCH",
            &path,
            json!({"reasoningEffort":"low"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        value(response).await["conversation"]["reasoningEffort"],
        "low"
    );
    // Omitted optional field reuses the saved choice, including older clients.
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages"),
            json!({"content":"Follow up", "model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let _ = response.into_body().collect().await.unwrap();
    let last = fake.seen.lock().unwrap().last().unwrap().clone();
    assert_eq!(last["body"]["reasoning_effort"], "low");
    for message in last["body"]["messages"].as_array().unwrap() {
        assert_eq!(message.as_object().unwrap().len(), 2);
        assert!(!message["content"].as_str().unwrap().contains("Plan α"));
    }
    let saved = state.store.get(owner, chat_id).await.unwrap();
    let branched = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/branch"),
            json!({"throughMessageId":saved.messages[1].id}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let branched = value(branched).await;
    assert_eq!(branched["conversation"]["reasoningEffort"], "low");
    assert_eq!(
        branched["conversation"]["messages"][1]["reasoningContent"],
        "Plan α then answer."
    );
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn thinking_only_cancellation_and_streamed_combined_byte_limit(pool: PgPool) {
    let (app, state, _, task) = fixture(pool).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let id = conversation(&app, &cookie, &csrf).await;
    let chat_id = Uuid::parse_str(&id).unwrap();
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"thinking-only","model":"fixture-model","reasoningEffort":"high"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let mut seen = String::new();
    while !seen.contains("then answer.") {
        seen.push_str(&String::from_utf8_lossy(
            &stream.next().await.unwrap().unwrap(),
        ));
    }
    let blocked = app
        .clone()
        .oneshot(req(
            "PATCH",
            &format!("/api/conversations/{id}"),
            json!({"reasoningEffort":"none"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::CONFLICT);
    drop(stream);
    let progress = state.store.get(owner, chat_id).await.unwrap();
    let stopped = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/stop"),
            json!({"generationId":progress.active_generation_id.unwrap()}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(stopped.status(), StatusCode::OK);
    let saved = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let chat = state.store.get(owner, chat_id).await.unwrap();
            if chat.messages[1].status != "pending" {
                break chat;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(saved.messages[1].status, "interrupted");
    assert_eq!(saved.messages[1].content, "");
    assert_eq!(saved.messages[1].reasoning_content, "Plan α then answer.");
    assert_eq!(saved.reasoning_effort, "high");
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"oversized-reasoning","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let wire = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(wire.contains("event: error"));
    assert!(wire.contains("1 MiB storage limit"));
    let saved = state.store.get(owner, chat_id).await.unwrap();
    assert_eq!(saved.messages[3].status, "error");
    assert!(saved.messages[3]
        .error_message
        .as_ref()
        .is_some_and(|message| !message.is_empty()));
    assert_eq!(saved.messages[3].content, "");
    assert_eq!(
        saved.messages[3].reasoning_content.len(),
        obleth_chat::store::MAX_RESPONSE_BYTES
    );
    assert_eq!(state.metrics.streams.get(), 0);
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn background_completion_and_same_chat_regeneration_restore_selected_context(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool.clone()).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let owner = Uuid::parse_str(session["user"]["id"].as_str().unwrap()).unwrap();
    let id = conversation(&app, &cookie, &csrf).await;
    let chat = Uuid::parse_str(&id).unwrap();
    let path = format!("/api/conversations/{id}");
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages"),
            json!({"content":"background","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    // The acceptance event is available even before inference has answered.
    let mut stream = response.into_body().into_data_stream();
    let accepted = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&accepted).contains("event: meta"));
    drop(stream);
    let duplicate = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages"),
            json!({"content":"duplicate","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);
    let completed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let c = state.store.get(owner, chat).await.unwrap();
            if c.messages[1].status == "completed" {
                break c;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    assert!(completed.active_generation_id.is_none());
    let original = completed.messages[1].id;
    let regen = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages"),
            json!({"regenerateMessageId":original,"model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(regen.status(), StatusCode::OK);
    let _ = regen.into_body().collect().await.unwrap();
    let regenerated = state.store.get(owner, chat).await.unwrap();
    assert_eq!(regenerated.messages.len(), 2);
    assert_ne!(regenerated.messages[1].id, original);
    assert_eq!(regenerated.messages[1].versions.len(), 2);
    assert_eq!(state.store.list(owner).await.unwrap().len(), 1);
    let selected = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages/{original}/select"),
            json!(null),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(selected.status(), StatusCode::OK);
    let send = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("{path}/messages"),
            json!({"content":"follow-up","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    let _ = send.into_body().collect().await.unwrap();
    let body = fake.seen.lock().unwrap().last().unwrap()["body"].clone();
    // The system message tells the model what Chat draws; then the selected history.
    assert_eq!(body["messages"].as_array().unwrap().len(), 4);
    assert_eq!(body["messages"][0]["role"], "system");
    assert!(body["messages"][0]["content"]
        .as_str()
        .unwrap()
        .contains("```mermaid"));
    assert!(body["messages"][0]["content"]
        .as_str()
        .unwrap()
        .starts_with("# Right now\nToday is "));
    assert_eq!(body["messages"][1]["content"], "background");
    assert_eq!(body["messages"][2]["content"], "Hello α");
    assert_eq!(body["messages"][3]["content"], "follow-up");
    let final_chat = state.store.get(owner, chat).await.unwrap();
    assert_eq!(final_chat.messages.len(), 4);
    assert_eq!(final_chat.messages[1].id, original);
    assert_eq!(state.store.list(owner).await.unwrap().len(), 1);
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn metrics_need_the_configured_token(pool: PgPool) {
    let (app, mut state, _, task) = fixture(pool).await;
    // Without a token, metrics are open to a scraper that reaches Chat directly, and
    // not to a request a proxy passed on.
    assert_eq!(fetch(&app, "/metrics", &[]).await.status(), StatusCode::OK);
    for through in ["x-forwarded-for", "forwarded", "x-real-ip"] {
        let response = fetch(&app, "/metrics", &[(through, "203.0.113.9")]).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{through}");
    }
    state.metrics.require_token("scrape-fixture-token");
    let app = router(state, "branding".into());
    for headers in [
        vec![],
        vec![("authorization", "Bearer wrong-token")],
        vec![("authorization", "Basic scrape-fixture-token")],
        vec![("authorization", "Bearer scrape-fixture-token-and-more")],
    ] {
        let response = fetch(&app, "/metrics", &headers).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{headers:?}");
    }
    // With the token, through a proxy too.
    let response = fetch(
        &app,
        "/metrics",
        &[
            ("authorization", "Bearer scrape-fixture-token"),
            ("x-forwarded-for", "203.0.113.9"),
        ],
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("obleth_chat_http_requests_total"));
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn uploads_are_not_read_before_sign_in(pool: PgPool) {
    let (app, _state, _fake, task) = fixture(pool).await;
    // Bodies no signed-in request could send: one that is not a batch at all, and
    // one past every other route's size limit. Parsing either would answer 400,
    // 413 or 422; someone who is not signed in gets 401 whatever they sent.
    let collection =
        "/api/knowledge/collections/00000000-0000-0000-0000-000000000000/documents?name=a.txt";
    for (path, body) in [
        ("/api/batches", "{}".to_string()),
        ("/api/batches", "{\"name\":".to_string()),
        ("/api/batches", format!("{}{{}}", " ".repeat(300 * 1024))),
        (collection, "x".repeat(300 * 1024)),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("origin", ORIGIN)
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    // Signed in, the same routes read their body: a batch that is not one is a 400.
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/batches",
            json!({"name": "n"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        value(response).await["error"]["message"],
        "The batch could not be read"
    );
    // A batch runs only on a model the person may use, as a message does.
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            "/api/batches",
            json!({"name": "n", "model": "not-in-the-catalog", "template": "Tag {t}",
                "columns": ["t"], "rows": [["a"]]}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        value(response).await["error"]["message"],
        "This model is not available to your account"
    );
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn import_route_takes_another_apps_export_past_the_old_size_limit(pool: PgPool) {
    let (app, _state, _fake, task) = fixture(pool).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    // Larger than the 10 MiB Chat's own exports are held to.
    let export = json!([{"id": "big", "title": "Big", "meta": {"pad": "x".repeat(12 * 1024 * 1024)},
        "chat": {"history": {"currentId": "a", "messages": {
            "u": {"id": "u", "parentId": null, "role": "user", "content": "hello"},
            "a": {"id": "a", "parentId": "u", "role": "assistant", "content": "hi", "model": "llama3"}}}}}]);
    let mut request = req("POST", "/api/conversations/import", export, &cookie, &csrf);
    request
        .headers_mut()
        .insert("content-type", "application/octet-stream".parse().unwrap());
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let summary = value(response).await;
    assert_eq!(summary["source"], "open-webui");
    assert_eq!(summary["imported"], 1);
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_send_at_capacity_is_refused_before_any_discovery(pool: PgPool) {
    let (app, state, fake, task) = fixture(pool).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let _full = state
        .slots
        .clone()
        .try_acquire_many_owned(4)
        .expect("every slot is free");
    let listed = *fake.listed.lock().unwrap();
    let response = app
        .clone()
        .oneshot(req(
            "POST",
            &format!("/api/conversations/{id}/messages"),
            json!({"content":"hello","model":"fixture-model"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(*fake.listed.lock().unwrap(), listed);
    assert!(fake.seen.lock().unwrap().is_empty());
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_group_share_without_a_group_is_refused(pool: PgPool) {
    let (app, _, _, task) = fixture(pool).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let response = app
        .clone()
        .oneshot(req(
            "PUT",
            &format!("/api/conversations/{id}/share"),
            json!({"scope":"group"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let shared = fetch(
        &app,
        &format!("/api/conversations/{id}/share"),
        &[("cookie", &cookie)],
    )
    .await;
    assert_eq!(value(shared).await["share"]["scope"], "none");
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn a_shared_chat_answers_not_modified_until_it_changes(pool: PgPool) {
    let (app, _, _, task) = fixture(pool).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let share = app
        .clone()
        .oneshot(req(
            "PUT",
            &format!("/api/conversations/{id}/share"),
            json!({"scope":"signed_in"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(share.status(), StatusCode::OK);
    let path = format!("/api/shared/{id}");
    let first = fetch(&app, &path, &[("cookie", &cookie)]).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["cache-control"], "private, no-cache");
    let tag = first.headers()["etag"].to_str().unwrap().to_owned();
    let again = fetch(&app, &path, &[("cookie", &cookie), ("if-none-match", &tag)]).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(again.headers()["etag"], tag.as_str());
    assert!(again
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    // A new title is a new version.
    let renamed = app
        .clone()
        .oneshot(req(
            "PATCH",
            &format!("/api/conversations/{id}"),
            json!({"title":"Renamed"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(renamed.status(), StatusCode::OK);
    let changed = fetch(&app, &path, &[("cookie", &cookie), ("if-none-match", &tag)]).await;
    assert_eq!(changed.status(), StatusCode::OK);
    assert_ne!(changed.headers()["etag"], tag.as_str());
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn an_owner_watching_a_chat_is_told_when_it_has_not_changed(pool: PgPool) {
    let (app, _, _, task) = fixture(pool).await;
    let (cookie, csrf, _) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let path = format!("/api/conversations/{id}");
    let first = fetch(&app, &path, &[("cookie", &cookie)]).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["cache-control"], "no-store");
    let tag = first.headers()["etag"].to_str().unwrap().to_owned();
    let again = fetch(&app, &path, &[("cookie", &cookie), ("if-none-match", &tag)]).await;
    assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
    assert!(again
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .is_empty());
    let renamed = app
        .clone()
        .oneshot(req(
            "PATCH",
            &path,
            json!({"title":"Renamed"}),
            &cookie,
            &csrf,
        ))
        .await
        .unwrap();
    assert_eq!(renamed.status(), StatusCode::OK);
    let changed = fetch(&app, &path, &[("cookie", &cookie), ("if-none-match", &tag)]).await;
    assert_eq!(changed.status(), StatusCode::OK);
    assert_ne!(changed.headers()["etag"], tag.as_str());
    task.abort();
}

#[sqlx::test(migrations = "./migrations")]
async fn reading_a_chat_does_not_wait_for_the_owners_lock(pool: PgPool) {
    let (app, state, _, task) = fixture(pool.clone()).await;
    let (cookie, csrf, session) = login(&app, "test-admin").await;
    let id = conversation(&app, &cookie, &csrf).await;
    let owner: Uuid = session["user"]["id"].as_str().unwrap().parse().unwrap();
    let mut held = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
        .bind(owner)
        .execute(&mut *held)
        .await
        .unwrap();
    let read = tokio::time::timeout(
        Duration::from_secs(2),
        fetch(
            &app,
            &format!("/api/conversations/{id}"),
            &[("cookie", &cookie)],
        ),
    )
    .await
    .expect("the read waited for the owner's lock");
    assert_eq!(read.status(), StatusCode::OK);
    held.rollback().await.unwrap();
    // A chat whose reply lease expired is still recovered when read.
    let chat: Uuid = id.parse().unwrap();
    let turn = state
        .store
        .start_turn(owner, chat, "Question", "fixture-model", "", 0.7, 128)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE conversations SET generation_expires=NOW()-INTERVAL '1 second' WHERE id=$1",
    )
    .bind(chat)
    .execute(&pool)
    .await
    .unwrap();
    let recovered = state.store.get(owner, chat).await.unwrap();
    let reply = recovered
        .messages
        .iter()
        .find(|m| m.id == turn.assistant_id)
        .unwrap();
    assert_eq!(reply.status, "interrupted");
    task.abort();
}

/// Groups, projects and sharing answer with these exact bytes: the keys, their
/// casing, nulls and order the web interface reads.
#[sqlx::test(migrations = "./migrations")]
async fn groups_projects_and_shares_answer_the_same_json(pool: PgPool) {
    let (app, _, _, task) = fixture(pool.clone()).await;
    let (cookie, _, _) = login(&app, "test-admin").await;
    let admin: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE username = 'test-admin'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let id = |n: u128| Uuid::from_u128(n);
    let at: chrono::DateTime<chrono::Utc> = "2026-11-21T10:00:00Z".parse().unwrap();
    for statement in [
        "INSERT INTO users (id, username, display_name, role, password_hash) VALUES ('00000000-0000-0000-0000-000000000001', 'bea', 'Bea', 'user', 'x')",
        "INSERT INTO user_groups (id, name, description) VALUES ('00000000-0000-0000-0000-000000000011', 'Lab', 'Wet lab'), ('00000000-0000-0000-0000-000000000012', 'Alpha', '')",
        "INSERT INTO user_group_members (group_id, user_id) VALUES ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001'), ('00000000-0000-0000-0000-000000000011', $1)",
        "INSERT INTO projects (id, owner_id, name, description, instructions, color, scope, group_id, updated_at) VALUES ('00000000-0000-0000-0000-000000000021', $1, 'Thesis', 'Chapters', 'Be brief', 'gold', 'group', '00000000-0000-0000-0000-000000000011', $2), ('00000000-0000-0000-0000-000000000022', $1, 'Notes', '', '', 'blue', 'personal', NULL, $2)",
        "INSERT INTO knowledge_collections (id, owner_id, name, scope, group_id) VALUES ('00000000-0000-0000-0000-000000000031', '00000000-0000-0000-0000-000000000001', 'Papers', 'group', '00000000-0000-0000-0000-000000000011')",
        "INSERT INTO project_collections (project_id, collection_id) VALUES ('00000000-0000-0000-0000-000000000021', '00000000-0000-0000-0000-000000000031')",
        "INSERT INTO conversations (id, owner_id, title, model, project_id, share_scope, share_group_id, updated_at) VALUES ('00000000-0000-0000-0000-000000000041', $1, 'Draft', 'm', '00000000-0000-0000-0000-000000000021', 'group', '00000000-0000-0000-0000-000000000011', $2), ('00000000-0000-0000-0000-000000000042', $1, 'Loose', 'm', NULL, 'none', NULL, $2), ('00000000-0000-0000-0000-000000000043', '00000000-0000-0000-0000-000000000001', 'Bea''s', 'm', NULL, 'group', '00000000-0000-0000-0000-000000000011', $2)",
    ] {
        let query = sqlx::query(statement);
        let query = if statement.contains("$1") { query.bind(admin) } else { query };
        let query = if statement.contains("$2") { query.bind(at) } else { query };
        query.execute(&pool).await.unwrap();
    }
    let mut answers = String::new();
    for path in [
        "/api/groups".to_owned(),
        format!("/api/groups/{}", id(0x11)),
        "/api/projects".to_owned(),
        format!("/api/projects/{}", id(0x21)),
        format!("/api/projects/{}", id(0x22)),
        format!("/api/conversations/{}/project", id(0x41)),
        format!("/api/conversations/{}/project", id(0x42)),
        format!("/api/conversations/{}/share", id(0x41)),
        format!("/api/conversations/{}/share", id(0x42)),
    ] {
        let response = fetch(&app, &path, &[("cookie", &cookie)]).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        answers.push_str(&format!(
            "{path}\n{}\n",
            String::from_utf8(body.to_vec()).unwrap()
        ));
    }
    let shared = fetch(
        &app,
        &format!("/api/shared/{}", id(0x43)),
        &[("cookie", &cookie)],
    )
    .await;
    answers.push_str(&format!("shared\n{}\n", value(shared).await["share"]));
    let answers = answers
        .replace(&admin.to_string(), "ADMIN")
        .replace("00000000-0000-0000-0000-0000000000", "#");
    assert_eq!(answers, ANSWERS);
    task.abort();
}

const ANSWERS: &str = r##"/api/groups
{"canManage":true,"groups":[{"chats":2,"collections":1,"description":"Wet lab","id":"#11","member":true,"members":2,"name":"Lab","projects":1},{"chats":0,"collections":0,"description":"","id":"#12","member":false,"members":0,"name":"Alpha","projects":0}]}
/api/groups/#11
{"canManage":true,"chats":[{"id":"#41","mine":true,"ownerName":"test-admin","title":"Draft","updatedAt":"2026-11-21T10:00:00Z"},{"id":"#43","mine":false,"ownerName":"Bea","title":"Bea's","updatedAt":"2026-11-21T10:00:00Z"}],"collections":[{"documents":0,"id":"#31","name":"Papers","ownerName":"Bea"}],"group":{"chats":2,"collections":1,"description":"Wet lab","id":"#11","member":true,"members":2,"name":"Lab","projects":1},"members":[{"displayName":"Bea","id":"#01","username":"bea"},{"displayName":"test-admin","id":"ADMIN","username":"test-admin"}],"moreChats":false,"moreMembers":false,"projects":[{"color":"gold","description":"Chapters","id":"#21","mine":true,"name":"Thesis","ownerName":"test-admin","saved":0}]}
/api/projects
{"groups":[{"id":"#12","name":"Alpha"},{"id":"#11","name":"Lab"}],"projects":[{"chats":0,"color":"blue","description":"","groupId":null,"groupName":null,"id":"#22","instructions":"","mine":true,"name":"Notes","ownerName":"test-admin","saved":0,"scope":"personal","updatedAt":"2026-11-21T10:00:00Z"},{"chats":1,"color":"gold","description":"Chapters","groupId":"#11","groupName":"Lab","id":"#21","instructions":"Be brief","mine":true,"name":"Thesis","ownerName":"test-admin","saved":0,"scope":"group","updatedAt":"2026-11-21T10:00:00Z"}]}
/api/projects/#21
{"app":null,"chats":[{"id":"#41","title":"Draft","updatedAt":"2026-11-21T10:00:00Z"}],"collections":[{"documents":0,"id":"#31","name":"Papers"}],"moreChats":false,"project":{"chats":1,"color":"gold","description":"Chapters","groupId":"#11","groupName":"Lab","id":"#21","instructions":"Be brief","mine":true,"name":"Thesis","ownerName":"test-admin","saved":0,"scope":"group","updatedAt":"2026-11-21T10:00:00Z"},"saved":[]}
/api/projects/#22
{"app":null,"chats":[],"collections":[],"moreChats":false,"project":{"chats":0,"color":"blue","description":"","groupId":null,"groupName":null,"id":"#22","instructions":"","mine":true,"name":"Notes","ownerName":"test-admin","saved":0,"scope":"personal","updatedAt":"2026-11-21T10:00:00Z"},"saved":[]}
/api/conversations/#41/project
{"project":{"chats":1,"color":"gold","description":"Chapters","groupId":"#11","groupName":"Lab","id":"#21","instructions":"Be brief","mine":true,"name":"Thesis","ownerName":"test-admin","saved":0,"scope":"group","updatedAt":"2026-11-21T10:00:00Z"}}
/api/conversations/#42/project
{"project":null}
/api/conversations/#41/share
{"app":null,"groups":[{"id":"#12","name":"Alpha"},{"id":"#11","name":"Lab"}],"share":{"groupId":"#11","groupName":"Lab","ownerName":"test-admin","previewShared":false,"scope":"group"}}
/api/conversations/#42/share
{"app":null,"groups":[{"id":"#12","name":"Alpha"},{"id":"#11","name":"Lab"}],"share":{"groupId":null,"groupName":null,"ownerName":"test-admin","previewShared":false,"scope":"none"}}
shared
{"groupId":"#11","groupName":"Lab","ownerName":"Bea","preview":null,"previewShared":false,"scope":"group"}
"##;
